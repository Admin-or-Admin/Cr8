#!/bin/bash
# Tests the Linux engine with real containers, without root: everything runs in throwaway namespaces.
# Usage: linux/tests/e2e.sh WORK_DIR   (needs cargo, curl, python3, iproute2, iptables, a systemd user session)
set -u
work=$(realpath -m "${1:?work dir}"); src=$(realpath "$(dirname "$0")/..")
if [ -z "${CR8_INSIDE:-}" ]; then
  set -e
  mkdir -p "$work/home"; cd "$work"; rm -rf run; mkdir run
  alpine=b1382140c8e6c1b83d2aa7a1e2f1ea96d049110e9e75f79ea64af63ec0fa5a53
  echo "$alpine  alpine.tgz" | sha256sum -c --quiet 2>/dev/null || curl -sfL -o alpine.tgz https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-minirootfs-3.25.1-x86_64.tar.gz
  echo "$alpine  alpine.tgz" | sha256sum -c --quiet
  [ -n "${CR8_BIN:-}" ] || (cd "$src" && cargo build --release -q)
  cp --remove-destination "${CR8_BIN:-$src/target/release/cr8}" home/cr8
  CR8_INSIDE=1 exec systemd-run --user --scope -q -p Delegate=yes \
    unshare --user --map-root-user --map-auto --mount --cgroup timeout -k 5 "${LIMIT:-150}" bash "$(realpath "$src/tests/e2e.sh")" "$work"
fi

dir=$work/run
if [ -z "${CR8_READY:-}" ]; then # a group can only hand out limits once no process is left in it
  mkdir -p "$dir/cgroup"; mount -t cgroup2 none "$dir/cgroup"
  mount --bind "$dir/cgroup" /sys/fs/cgroup # some kernels refuse to mount it here directly, on top of the computer's own
  mkdir /sys/fs/cgroup/init /sys/fs/cgroup/cr8
  for p in $(cat /sys/fs/cgroup/cgroup.procs); do echo "$p" >/sys/fs/cgroup/init/cgroup.procs; done 2>/dev/null
  for ctl in $(cat /sys/fs/cgroup/cgroup.controllers); do echo "+$ctl" >/sys/fs/cgroup/cgroup.subtree_control; done
  CR8_READY=1 exec unshare --net --mount --pid --fork --mount-proc --kill-child bash "$0" "$work"
fi
mount -t tmpfs none /run; ip link set lo up
cd "$dir" || exit 1; export CR8_HOME=$work/home CR8_SOCKET=/run/cr8.sock SUDO_UID=0 HOME=$dir
cr8=$CR8_HOME/cr8 image=test:1 system=linux port=7100
serve=($image sh -c 'while :; do printf "HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\npage\n" | nc -l -p 80; done')
. "$src/../shared/tests/scenarios.sh"

start() {
  # What systemd does before it starts a service again.
  [ -d /sys/fs/cgroup/cr8 ] && echo 1 >/sys/fs/cgroup/cr8/cgroup.kill; for _ in $(seq 100); do find /sys/fs/cgroup/cr8 -depth -type d -exec rmdir {} \; 2>/dev/null; [ -d /sys/fs/cgroup/cr8 ] || break; sleep .1; done; mkdir -p /sys/fs/cgroup/cr8
  (echo $BASHPID >/sys/fs/cgroup/cr8/cgroup.procs; exec $cr8 daemon --data "$dir/data" 2>>"$dir/daemon.log") & daemon=$!; disown
  for _ in $(seq 100); do $cr8 version >/dev/null 2>&1 && return; sleep .1; done; $cr8 version; cat "$dir/daemon.log"; exit 1
}
restart_engine() { kill -9 "$(cat "$dir/daemon")"; sleep .5; start; echo $daemon >"$dir/daemon"; } # as after a crash

# ---- only on Linux ----

# What keeps a container inside.
isolation() {
  refuse() { run "${@:2}" >out.txt 2>&1 && bad "$1" || ok "$1"; }
  has "few rights" "$(run $image grep CapEff /proc/self/status)" '00000000[0-9a-f]{8}$'
  has "system calls are filtered" "$(run $image grep Seccomp: /proc/self/status)" 2
  refuse "cannot mount" $image mount -t tmpfs none /mnt
  refuse "cannot make a namespace" $image unshare -U true
  refuse "cannot make device files" $image mknod /x b 8 0
  refuse "cannot change the kernel's settings" $image sh -c 'echo 1 >/proc/sys/kernel/panic'
  refuse "cannot change the engine's program" --init $image sh -c 'exec 3</proc/1/exe && echo x >>/proc/self/fd/3'
  refuse "nothing goes over /proc" -v "$PWD:/proc/sys" $image true
  same "hidden kernel files" "$(run $image sh -c 'cat /proc/kcore /proc/keys /proc/timer_list 2>/dev/null | wc -c')" 0
  has "only its own processes" "$(run $image sh -c 'echo /proc/[0-9]* | wc -w')" '^[1-3]$'
  run --name big -m 32m $image sh -c 'tail /dev/zero' 2>/dev/null; same "a memory limit" $? 137
  has "a terminal" "$(script -qec "$cr8 run --rm -it $image tty" /dev/null </dev/null)" /dev/pts/0
}

networks() {
  $cr8 network create one >/dev/null; $cr8 network create two >/dev/null; $cr8 run -d --name other --network one $image >/dev/null
  same "reached by name in its network" "$(run --network one $image ping -c 1 -W 2 other >/dev/null; echo $?)" 0
  run --network two $image ping -c 1 -W 1 "$($cr8 inspect -f '{{.NetworkSettings.Networks.one.IPAddress}}' other)" >/dev/null; same "and not from another one" $? 1
  $cr8 rm -f other >/dev/null; $cr8 network rm one two >/dev/null
  # An internal network: its containers see each other, and nothing else.
  $cr8 network create --internal shut >/dev/null; $cr8 run -d --name open -p 7190:80 "${serve[@]}" >/dev/null; $cr8 run -d --name closed --network shut -p 7191:80 "${serve[@]}" >/dev/null
  local link; link=cr8-$($cr8 network inspect -f '{{.Id}}' shut | cut -c1-11); local us; us=$($cr8 network inspect -f '{{range .IPAM.Config}}{{.Gateway}}{{end}}' shut)
  same "a published port" "$(curl -s --retry 9 --retry-connrefused -m 5 http://127.0.0.1:7190)" page
  same "a published port of an internal network" "$(curl -s --retry 9 --retry-connrefused -m 5 http://127.0.0.1:7191)" page
  same "reached by name in an internal network" "$(run --network shut $image wget -T 3 -qO- http://closed)" page
  has "the gateway is known" "$us" '^[0-9.]+$'
  same "but not the published ports of others" "$(run --network shut $image wget -T 2 -qO- "http://$us:7190" 2>/dev/null)" ""
  same "also not over IPv6" "$(ip -o link show dev "$link" | wc -l)$(ip -6 addr show dev "$link")" 1
  has "and no names from outside" "$(run --network shut $image nslookup example.com 2>&1)" SERVFAIL
  $cr8 rm -f open closed >/dev/null; $cr8 network rm shut >/dev/null
}

devices() {
  $cr8 run -d --name aa $image >/dev/null; $cr8 run -d --name bb --user 1000 $image >/dev/null
  $cr8 device add /dev/full --name full >/dev/null; $cr8 device connect full aa bb >/dev/null
  for c in aa bb; do has "$c has the device" "$($cr8 exec $c sh -c 'echo x >/dev/cr8/full' 2>&1)" 'No space left'; done
  $cr8 device rm full >/dev/null; $cr8 exec aa ls /dev/cr8/full >/dev/null 2>&1; same "and gives it back" $? 1; $cr8 rm -f aa bb >/dev/null
}

registry() {
  python3 "$src/tests/registry.py" 5000 & local server=$!; for _ in $(seq 50); do curl -sf http://127.0.0.1:5000/v2/ && break; sleep .1; done
  $cr8 tag $image localhost:5000/team/mine:1; $cr8 push -q localhost:5000/team/mine:1 >/dev/null; same "push" $? 0
  $cr8 rmi localhost:5000/team/mine:1 >/dev/null; $cr8 pull -q localhost:5000/team/mine:1 >/dev/null; same "pull" "$(run localhost:5000/team/mine:1 echo works)" works; kill $server
}

window() {
  local test=$src/target/window/real-test; [ -x "$test" ] || { echo "SKIP: build it first with cmake, see CONTRIBUTING.md"; return; }
  $cr8 run -d --name seen $image sh -c 'echo hello from here; exec sleep 1000' >/dev/null
  QT_QPA_PLATFORM=offscreen QT_FORCE_STDERR_LOGGING=1 timeout 60 "$test" >window.txt 2>&1; same "the window with this engine" $? 0; grep -A4 '^FAIL' window.txt; $cr8 rm -f seen >/dev/null
}

start; echo $daemon >daemon
$cr8 import --change 'CMD ["sh","-c","trap exit TERM; sleep 1000 & wait"]' "$work/alpine.tgz" $image >import.txt 2>&1 || { cat import.txt daemon.log; exit 1; }
everything isolation networks devices registry window; code=$?

$cr8 rm -f $($cr8 ps -aq) >/dev/null 2>&1; $cr8 engine stop
left=$(grep -c "$dir/data" /proc/self/mountinfo)$(find /sys/fs/cgroup/cr8/containers -mindepth 1 -type d 2>/dev/null | wc -l)$(ip -br link | grep -c '^cr8-\|^veth')$(iptables-save | grep -c CR8)
same "no mounts, groups, networks or firewall rules are left" "$left" 0000; [ "$left" = 0000 ] || code=1
if grep -i panick daemon.log; then bad "the service had a bug"; code=1; fi
kill -9 "$(cat daemon)"; exit $code
