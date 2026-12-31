#!/bin/bash
# End-to-end test of the Linux engine, without root: every part runs in throwaway namespaces of its own, all at once.
# Usage: linux/tests/e2e.sh WORK_DIR [PART...]   (needs cargo, curl, python3, iproute2, iptables, git, a systemd user session)
set -u
work=$(realpath -m "${1:?work dir}"); shift; src=$(realpath "$(dirname "$0")/..")
if [ -z "${CR8_INSIDE:-}" ]; then
  set -e
  mkdir -p "$work/home"; cd "$work"
  alpine=b1382140c8e6c1b83d2aa7a1e2f1ea96d049110e9e75f79ea64af63ec0fa5a53
  echo "$alpine  alpine.tgz" | sha256sum -c --quiet 2>/dev/null || curl -sfL -o alpine.tgz https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-minirootfs-3.25.1-x86_64.tar.gz
  echo "$alpine  alpine.tgz" | sha256sum -c --quiet
  [ -n "${CR8_BIN:-}" ] || (cd "$src" && cargo build --release -q)
  cp --remove-destination "${CR8_BIN:-$src/target/release/cr8}" home/cr8
  set +e; pids=()
  for part in ${@:-core run net files build compose watch github snapshot device}; do
    mkdir -p "$work/$part"
    CR8_INSIDE=$part systemd-run --user --scope -q -p Delegate=yes \
      unshare --user --map-root-user --map-auto --mount --cgroup timeout -k 5 "${LIMIT:-150}" bash "$(realpath "$src/tests/e2e.sh")" "$work" >"$work/$part.log" 2>&1 & pids+=($!)
  done
  failed=0; for p in "${pids[@]}"; do wait $p || failed=1; done
  for part in ${@:-core run net files build compose watch github snapshot device}; do sed "s/^/[$part] /" "$work/$part.log"; done
  exit $failed
fi

part=$CR8_INSIDE; dir=$work/$part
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
cr8=$CR8_HOME/cr8; fails=0
ok() { echo "PASS $1"; }; bad() { echo "FAIL $1"; fails=$((fails+1)); }
check() { local n=$1; shift; if timeout 40 "$@" >out.txt 2>&1; then ok "$n"; else bad "$n"; tail -5 out.txt; fi; }
refuse() { local n=$1; shift; if timeout 40 "$@" >out.txt 2>&1; then bad "$n"; tail -5 out.txt; else ok "$n"; fi; }
same() { [ "$2" = "$3" ] && ok "$1" || bad "$1: got '$2', expected '$3'"; }
has() { grep -qE -- "$3" <<<"$2" && ok "$1" || bad "$1: got '$2'"; }
now() { date +%s%N; }; since() { echo "$((($(now)-$1)/1000000)) ms"; }
until_ok() { for _ in $(seq 100); do "$@" >/dev/null 2>&1 && return 0; sleep .1; done; return 1; }
start() {
  # What systemd does before it starts a service again.
  [ -d /sys/fs/cgroup/cr8 ] && echo 1 >/sys/fs/cgroup/cr8/cgroup.kill; until_ok find /sys/fs/cgroup/cr8 -depth -type d -exec rmdir {} \;; mkdir -p /sys/fs/cgroup/cr8
  (echo $BASHPID >/sys/fs/cgroup/cr8/cgroup.procs; exec $cr8 daemon --data "$dir/data" 2>>daemon.log) & daemon=$!
  until_ok $cr8 version || { $cr8 version; cat daemon.log; exit 1; }; }
stop() { kill "$daemon" 2>/dev/null; wait "$daemon"; }
finish() { stop; rm -rf "${dir:?}/data" "${dir:?}"/*.gz.out; if grep -i panick daemon.log; then bad "the service had a bug"; fi; echo "$fails failed"; exit $((fails > 0)); }
rm -rf "${dir:?}/data" "${dir:?}/daemon.log"; start
$cr8 import --change 'CMD ["sh","-c","trap exit TERM; sleep 1000 & wait"]' "$work/alpine.tgz" test:1 >import.txt 2>&1 && ok "import" || { bad import; cat import.txt; finish; }
run="$cr8 run --rm test:1"

core() {
  for i in 1 2 3 4 5 6 7 8; do $cr8 create --name race$i test:1 >/dev/null; $cr8 start race$i >/dev/null & sleep 0.0$i; timeout 10 $cr8 rm -f race$i >/dev/null 2>&1; done; wait $(jobs -p | grep -v "^$daemon$")
  same "removing one that is just starting" "$($cr8 ps -aq --filter name=race)" ""
  run5() { local t=$(now); for i in 1 2 3 4 5; do $cr8 run --rm "$@" test:1 true; done; echo "$((($(now)-t)/5000000)) ms"; }
  echo "TIME container run: $(run5), without network: $(run5 --network none)"
  same "piped input" "$(head -c 300000 /dev/zero | $cr8 run --rm -i test:1 wc -c)" 300000
  $run sh -c 'exit 7'; same "exit code" $? 7
  $run nothing-like-this 2>out.txt; same "unknown program" $? 127
  mkdir -p app; cat >app/compose.yaml <<'Y'
services:
  db:
    image: test:1
    init: true
    command: ["sh","-c","echo loading; sleep 3; touch /ready; echo ready; exec sleep 1000"]
    healthcheck: {test: ["CMD","test","-f","/ready"]}
  web:
    image: test:1
    init: true
    command: ["sh","-c","ping -c 1 db && echo hello from web; exec sleep 1000"]
    depends_on: {db: {condition: service_healthy}}
Y
  cd app; t=$(now); check "compose up" $cr8 compose up -d; echo "TIME compose up with a 3 s start: $(since $t)"; $cr8 why app-db-1 >../why.txt; cd ..
  has "compose services find each other" "$($cr8 logs app-web-1)" 'hello from web'
  has "why finds the slow step" "$(cat why.txt)" 'after:  loading'
  mcp() { printf '%s\n' "$1" | $cr8 mcp; }
  has "mcp overview" "$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"overview","arguments":{}}}')" 'app-db-1.*healthy.*ready in'
  has "mcp start_and_wait" "$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"start_and_wait","arguments":{"container":"app-db-1","restart":true}}}')" 'Healthy after'
  has "mcp cr8 reports failure" "$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cr8","arguments":{"args":["run","--rm","test:1","sh","-c","echo no; exit 3"]}}}')" '"isError":true'
  echo "RAM service, engine included: $(awk '/VmRSS/{print $2/1024" MB"}' /proc/$daemon/status)"
  $cr8 run --rm -v old:/d test:1 sh -c 'echo keep > /d/f'; check "volume rename" $cr8 volume rename old new
  same "data survives the rename" "$($cr8 run --rm -v new:/d test:1 cat /d/f)" keep
  $cr8 run --rm -v new:/d test:1 sh -c 'mkdir "/d/a b"; echo deep >"/d/a b/g"; ln -s /etc /d/out; mkfifo /d/pipe'; files() { curl -s -m 10 --unix-socket $CR8_SOCKET "http://x/_cr8/volumes/$1?name=new&path=${2:-}"; }
  has "files in a volume" "$(files files)" '"Kind":"folder".*"Name":"a b"'; same "a file in it, or its start" "$(files file a%20b/g) $(files file 'f&limit=2')" "deep ke"
  has "no way out of a volume" "$(files files out)$(files file out/passwd)$(files file ../volume.json)$(files file pipe)" '^(\{"message":[^}]*\}){4}$'
  check "volume export" $cr8 volume export new v.gz.out; check "volume import" $cr8 volume import copy v.gz.out
  same "data survives export and import" "$($cr8 run --rm -v copy:/d test:1 cat /d/f)" keep
  refuse "export never overwrites" $cr8 volume export new v.gz.out
  echo garbage >bad.gz.out; $cr8 volume import junk bad.gz.out 2>/dev/null; refuse "failed import cleans up" $cr8 volume inspect junk
  refuse "rename never overwrites" $cr8 volume rename new copy
  if [ -x "$src/target/window/window-test" ]; then
    mkdir -p window; QT_QPA_PLATFORM=offscreen "$src/target/window/window-test" --real "$dir/window" 2>&1 | grep -E '^(PASS|FAIL)' >window.txt; cat window.txt
    grep -q PASS window.txt && ! grep -q FAIL window.txt || bad "window"
  else echo "SKIP window: build it first with cmake, see the README"; fi
  (cd app && $cr8 compose stop -t 1 2>/dev/null)
  echo n | $cr8 clean >clean.txt; has "clean asks first" "$(cat clean.txt)" 'Nothing was deleted'; same "clean deleted nothing" "$($cr8 ps -aq | wc -l)" 2
  has "clean by age" "$($cr8 clean --yes --unused-for 1h)" 'Nothing to clean'; refuse "clean with a bad age" $cr8 clean --unused-for soon
  refuse "prune with an unknown filter" $cr8 container prune -f --filter colour=red; $cr8 container prune -f --filter until=1h >/dev/null; same "prune by age" "$($cr8 ps -aq | wc -l)" 2
  $cr8 clean --yes >/dev/null; same "clean keeps volumes" "$($cr8 ps -aq | wc -l) $($cr8 volume ls -q | wc -l)" "0 2"
  $cr8 engine stop; has "engine stops" "$($cr8 engine status)" stopped
  t=$(now); $cr8 ps >/dev/null && echo "TIME stopped engine to 'cr8 ps' answered: $(since $t)"
}

run() {
  $cr8 run -d --name t1 -p 7100:80 -l a=b test:1 >out.txt; same "detached" "$(wc -c <out.txt)" 65
  has "ps" "$($cr8 ps)" "^CONTAINER ID +IMAGE +COMMAND +CREATED +STATUS +PORTS +NAMES
$(cut -c1-12 out.txt) +test:1 +\"sh -c 'trap exit.*…\" +.* ago +Up .* +0.0.0.0:7100->80/tcp.* +t1"
  same "ps -q" "$($cr8 ps -q)" "$(cut -c1-12 out.txt)"
  $cr8 exec t1 no-such-program 2>/dev/null; same "exec of nothing" "$?" 127
  $cr8 run --rm --name t1 test:1 true 2>/dev/null; same "name in use" $? 125
  $cr8 run --rm -v nope test:1 true 2>/dev/null; same "mistake" $? 125
  $cr8 run --rm test:1 /etc/hosts 2>/dev/null; same "not a program" $? 126
  same "both outputs" "$($cr8 run --rm test:1 sh -c 'echo a; echo b >&2; echo c' 2>&1 >/dev/null)" b
  (sleep 1.5; pkill -INT -f 'run --rm --name sig') & $cr8 run --rm --name sig test:1 sh -c 'trap "echo caught; exit 4" INT; while :; do sleep .1; done' >out.txt; same "signals" "$? $(cat out.txt)" "4 caught"
  same "reader goes away" "$($cr8 run --rm test:1 sh -c 'i=0; while [ $i -lt 200 ]; do echo $i; i=$((i+1)); done' | head -1)" 0
  cat >keys.py <<'P'
import pty, os, sys, time, select, fcntl, termios, struct
def talk(args, steps):
    pid, fd = pty.fork()
    size = lambda fd: fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 33, 77, 0, 0))
    if pid == 0: size(0); os.execvp(args[0], args)
    out = b""
    for wait, keys in steps:
        end = time.time() + 8
        while wait not in out and time.time() < end:
            if select.select([fd], [], [], .1)[0]:
                try: out += os.read(fd, 9999)
                except OSError: break
        if wait not in out: return "no " + wait.decode() + " in " + repr(out)
        out = b""; os.write(fd, keys) if keys else None
    return "exit %d" % os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
cr8 = sys.argv[1]
print(talk([cr8, "run", "--rm", "-it", "test:1", "sh"], [(b"# ", b"stty size\n"), (b"33 77", b"\x10x\x03exit 6\n"), (b"exit 6", b"")]), end=", ")
print(talk([cr8, "exec", "-it", "t1", "sh"], [(b"# ", b"exit 7\n"), (b"exit 7", b"")]), end=", ")
print(talk([cr8, "run", "-it", "--name", "left", "test:1", "sh"], [(b"# ", b"\x10\x11")]))
P
  same "terminal" "$(python3 keys.py $cr8) $($cr8 ps -q -f name=left | wc -l)" "exit 6, exit 7, exit 0 1"
  $cr8 rm -f t1 left >/dev/null
  $cr8 run -d --name aa --init -e X=1 -h box --label l=1 test:1 sh -c 'echo out; echo err >&2; trap "echo bye; exit 5" TERM; while :; do sleep .1; done' >/dev/null
  same "exec" "$($cr8 exec -e Y=2 -w /etc -u 1000:7 aa sh -c 'echo $X$Y $PWD $(id -u):$(id -g) $(hostname)')" "12 /etc 1000:7 box"
  $cr8 exec aa sh -c 'exit 9'; same "exec exit code" $? 9
  same "exec piped input" "$(echo hi | $cr8 exec -i aa cat)" hi
  has "terminal" "$(script -qec "$cr8 run --rm -it test:1 sh -c 'tty; stty size'" /dev/null </dev/null)" '/dev/pts/0'
  has "top" "$($cr8 top aa)" 'sleep|sh -c'
  has "stats" "$($cr8 stats --no-stream --format '{{.MemUsage}} {{.PIDs}}' aa)" '[1-9].*iB / .* [2-9]'
  check "pause" $cr8 pause aa; refuse "exec while paused" $cr8 exec aa true; check "unpause" $cr8 unpause aa
  $cr8 stop aa >/dev/null; same "stop sends TERM" "$($cr8 logs aa 2>/dev/null | tr '\n' ' ')$($cr8 inspect -f '{{.State.ExitCode}}' aa)" "out bye 5"
  $cr8 start aa >/dev/null; timeout 5 $cr8 logs -f aa >follow.txt 2>/dev/null & sleep .5; $cr8 logs --clear aa; same "cleared log" "$($cr8 logs aa 2>&1 | wc -c)" 0; $cr8 stop aa >/dev/null; wait $!
  has "whoever follows it goes on" "$(tail -1 follow.txt)" bye; $cr8 start aa >/dev/null; sleep .3; $cr8 stop aa >/dev/null
  printf 'FROM scratch\nCOPY --from=test:1 /bin/busybox /busybox\nCOPY --from=test:1 /lib/ /lib/\nCOPY --from=test:1 /etc/hostname /secret\nENTRYPOINT ["/busybox"]\nCMD ["sleep", "1000"]\n' | $cr8 build -q -t bare - >/dev/null; $cr8 run -d --name bare -u 1234 -v bare:/data bare >/dev/null; refuse "an image without a shell" $cr8 exec bare sh -c :
  same "debug sees its processes, files and network" "$($cr8 debug --image test:1 bare sh -c 'tr "\0" " " </proc/1/cmdline; ls /proc/1/root/busybox; hostname; echo new >/proc/1/root/data/f' | tr '\n' ' ')$($cr8 run --rm -v bare:/d test:1 cat /d/f)" "/busybox sleep 1000 /proc/1/root/busybox $($cr8 inspect -f '{{.Id}}' bare | cut -c1-12) new"
  same "and nothing stays of it" "$($cr8 ps -aq --filter label=cr8.debug=true | wc -l)" 0; same "--pid container:" "$($cr8 run --rm --pid container:bare test:1 sh -c 'ps | grep -c "[b]usybox sleep"')" 1
  $cr8 stop -t 0 bare >/dev/null; refuse "debug needs it to run" $cr8 debug --image test:1 bare true; has "says what else there is" "$(cat out.txt)" 'cr8 logs bare'; $cr8 rm bare >/dev/null; $cr8 volume rm bare >/dev/null
  same "separate error output" "$($cr8 logs aa 2>&1 >/dev/null)" err
  $cr8 start aa >/dev/null; $cr8 kill -s KILL aa >/dev/null; $cr8 wait aa >out.txt; same "kill" "$(cat out.txt)" 137
  check "rm" $cr8 rm -f aa

  $cr8 run --name big -m 32m test:1 sh -c 'tail /dev/zero' 2>/dev/null; same "memory limit" "$? $($cr8 inspect -f '{{.State.OOMKilled}}' big)" "137 true"
  same "limits" "$($cr8 run --rm -m 64m --cpus 0.5 --pids-limit 50 test:1 sh -c 'cd /sys/fs/cgroup; cat memory.max cpu.max pids.max' | tr '\n' ' ')" "67108864 50000 100000 50 "
  has "update" "$($cr8 run -d --name uu -m 64m test:1 >/dev/null; $cr8 update -m 128m --memory-swap 128m uu; $cr8 exec uu cat /sys/fs/cgroup/memory.max)" 134217728
  same "user" "$($cr8 run --rm -u nobody test:1 id -un)" nobody
  same "ulimit" "$($cr8 run --rm --ulimit nofile=123 test:1 sh -c 'ulimit -n')" 123
  same "init" "$($cr8 run --rm --init test:1 sh -c 'cat /proc/1/cmdline | tr "\0" " " | grep -c __container')" 1
  same "tmpfs and shm" "$($cr8 run --rm --tmpfs /t:size=1m --shm-size 2m test:1 sh -c 'df -k /t /dev/shm | awk "NR>1{print \$2}"' | tr '\n' ' ')" "1024 2048 "

  # What keeps a container inside.
  refuse "cannot change the engine's program" $cr8 run --rm --init test:1 sh -c 'exec 3</proc/1/exe && echo x >>/proc/self/fd/3'
  has "nor its rights" "$($cr8 run --rm --init test:1 chmod 700 /proc/1/exe 2>&1)" 'Read-only file system|Permission denied'
  refuse "read-only root" $cr8 run --rm --read-only test:1 touch /x
  has "few capabilities" "$($run grep CapEff /proc/self/status)" '00000000[0-9a-f]{8}$'
  has "system call filter" "$($run grep -E 'Seccomp:' /proc/self/status)" '2'
  refuse "cannot mount" $run mount -t tmpfs none /mnt
  refuse "cannot make a namespace" $run unshare -U true
  refuse "cannot change the kernel's settings" $run sh -c 'echo 1 >/proc/sys/kernel/panic'
  refuse "cannot write to sysfs" $run sh -c 'echo +cpu >/sys/fs/cgroup/cgroup.subtree_control'
  same "hidden kernel files" "$($run sh -c 'cat /proc/kcore /proc/keys /proc/timer_list 2>/dev/null | wc -c')" 0
  same "no files of the engine leak in" "$($run sh -c 'ls /proc/self/fd | wc -l')" 4
  has "only its own processes" "$($run sh -c 'echo /proc/[0-9]* | wc -w')" '^[1-3]$'
  refuse "no device files" $run mknod /x b 8 0
  same "a process limit without asking" "$($run cat /sys/fs/cgroup/pids.max) $($cr8 run --rm --pids-limit -1 test:1 cat /sys/fs/cgroup/pids.max)" "8192 max"
  mkdir -p over; echo 1.0 >over/uptime; refuse "nothing over /proc" $cr8 run --rm -v "$dir/over:/proc/sys" test:1 true; refuse "or /sys" $cr8 run --rm --tmpfs /sys/kernel test:1 true
  same "but what LXCFS shows is fine" "$($cr8 run --rm -v "$dir/over/uptime:/proc/uptime" test:1 cat /proc/uptime)" 1.0
  refuse "a bad device permission" $cr8 run --rm --device /dev/null:/dev/x:q test:1 true
  has "privileged gives rights" "$($cr8 run --rm --privileged test:1 sh -c 'mount -t tmpfs none /mnt && echo yes')" yes

  # Restarts, and what a crash of the service leaves behind.
  $cr8 run -d --name again --restart on-failure:2 test:1 sh -c 'echo run; exit 1' >/dev/null
  until_ok sh -c "[ \$($cr8 logs again | wc -l) = 3 ]"; sleep 1; same "restart policy" "$($cr8 logs again | wc -l) $($cr8 inspect -f '{{.State.Status}}' again)" "3 exited"
  $cr8 run -d --name sick --label cr8.restart-unhealthy=true --health-cmd 'test ! -e /bad' --health-interval 200ms --health-retries 2 test:1 >/dev/null; until_ok sh -c "$cr8 ps | grep -q '(healthy)'"
  $cr8 exec sick touch /bad; until_ok sh -c "[ \$($cr8 inspect -f '{{.RestartCount}}' sick) -ge 1 ]"; has "unhealthy containers restart" "$($cr8 inspect -f '{{.RestartCount}}' sick)" '[1-9]'
  $cr8 exec sick rm /bad; $cr8 stop -t 1 sick >/dev/null; sleep .5; same "but not after a stop" "$($cr8 inspect -f '{{.State.Running}}' sick)" false; $cr8 rm sick >/dev/null
  $cr8 run -d --name keep --restart always -v vol:/v test:1 sh -c 'echo x >>/v/f; echo x >>/f; exec sleep 1000' >/dev/null; $cr8 run -d --name gone test:1 >/dev/null; sleep .5
  kill -9 $daemon; wait $daemon 2>/dev/null; sleep .2; start
  until_ok $cr8 exec keep true; same "comes back after a crash" "$($cr8 exec keep sh -c 'cat /v/f /f | wc -l') $($cr8 inspect -f '{{.State.Running}}' gone)" "4 false"
  same "nothing left running" "$(find /sys/fs/cgroup/cr8 -name cgroup.procs -path '*containers*' -exec cat {} + | wc -l)" "$($cr8 ps -q | wc -l)"
  $cr8 rm -fv $($cr8 ps -aq) >/dev/null; stop
  same "nothing left mounted" "$(grep -c "$dir/data" /proc/self/mountinfo)" 0
  same "no groups left" "$(find /sys/fs/cgroup/cr8/containers -mindepth 1 -type d 2>/dev/null | wc -l)" 0
  start
}

net() {
  $cr8 run -d --name steady test:1 >/dev/null; router() { $cr8 exec steady sh -c 'ping -c1 -W1 $(ip route | awk "/default/ {print \$3}") >/dev/null; ip neigh | grep -o "lladdr [^ ]*"'; }
  before=$(router); $cr8 run --rm test:1 true; $cr8 run --rm test:1 true
  same "the router keeps its address when containers come and go" "$(router)" "$before"; $cr8 rm -f steady >/dev/null
  serve='while :; do printf "HTTP/1.0 200 OK\r\n\r\nhi" | nc -l -p 80 >/dev/null; done'
  $cr8 run -d --name web -p 8088:80 -p 127.0.0.1:0:80 test:1 sh -c "$serve" >/dev/null; until_ok curl -sf --max-time 2 http://127.0.0.1:8088/
  same "published port" "$(curl -sf --max-time 5 http://127.0.0.1:8088/)" hi
  same "published port on IPv6" "$(curl -sf --max-time 5 'http://[::1]:8088/')" hi
  same "random port" "$(curl -sf --max-time 5 "http://$($cr8 port web 80 | grep 127.0.0.1)/")" hi
  refuse "taken port" $cr8 run --rm -p 8088:80 test:1 true
  has "doctor port" "$($cr8 doctor 8088)" used
  $cr8 run -d --name udp -p 5353:53/udp test:1 nc -u -l -p 53 -e cat >/dev/null; sleep .5
  same "published UDP port" "$(python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(5); s.sendto(b"ping", ("127.0.0.1", 5353)); print(s.recv(9).decode())')" ping

  # A visitor from another computer, played by a network of its own.
  ip netns add far; ip link add r0 type veth peer name r1 netns far; ip addr add 192.0.2.1/24 dev r0; ip link set r0 up; ip -n far addr add 192.0.2.7/24 dev r1; ip -n far link set r1 up; ip -n far route add default via 192.0.2.1
  $cr8 run -d --name who -p 8099:80 -p 5354:53/udp test:1 sh -c 'while :; do nc -l -p 80 -e cat /proc/net/tcp6; done & while :; do nc -u -l -p 53 -e cat /proc/net/udp6; done' >/dev/null; sleep .5
  has "the visitor's real address" "$(ip netns exec far python3 -c 'import socket; print(socket.create_connection(("192.0.2.1", 8099), 5).makefile().read())')" 'FFFF0000070200C0:'
  has "the visitor's real address over UDP" "$(ip netns exec far python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(5); s.sendto(b"ping", ("192.0.2.1", 5354)); print(s.recv(9999).decode())')" 'FFFF0000070200C0:'
  has "a visitor from here" "$(python3 -c 'import socket; print(socket.create_connection(("127.0.0.1", 8099), 5).makefile().read())')" 'FFFF000001[0-9A-F]*D20A:[0-9A-F]* 0'
  has "a visitor from another container" "$($cr8 run --rm test:1 nc -w 3 host.docker.internal 8099 </dev/null)" 'FFFF000001[0-9A-F]*D20A:[0-9A-F]* 0'
  $cr8 run -d --name echo -p 8098:80 test:1 sh -c 'while :; do nc -l -p 80 -e cat; done' >/dev/null; sleep .3
  same "a lot of data both ways" "$(ip netns exec far python3 -c '
import socket, threading, os, hashlib
s = socket.create_connection(("192.0.2.1", 8098), 5); d = os.urandom(1 << 20) * 30
threading.Thread(target=lambda: (s.sendall(d), s.shutdown(1))).start()
print(hashlib.md5(s.makefile("rb").read()).digest() == hashlib.md5(d).digest())')" True
  ip link del r0; ip netns del far

  check "network create" $cr8 network create one; check "network with a subnet" $cr8 network create --subnet 10.99.0.0/24 --internal two
  $cr8 run -d --name s1 --network one --network-alias other test:1 >/dev/null; $cr8 run -d --name s2 --network two --ip 10.99.0.9 test:1 >/dev/null
  check "names" $cr8 run --rm --network one test:1 ping -c 1 -W 2 s1; check "aliases" $cr8 run --rm --network one test:1 ping -c 1 -W 2 other
  check "chosen address" $cr8 run --rm --network two test:1 ping -c 1 -W 2 10.99.0.9
  refuse "networks are apart (name)" $cr8 run --rm --network one test:1 ping -c 1 -W 1 s2
  refuse "networks are apart (address)" $cr8 run --rm --network one test:1 ping -c 1 -W 1 10.99.0.9
  check "network connect" $cr8 network connect two s1; check "both networks" $cr8 exec s1 ping -c 1 -W 2 s2
  check "network disconnect" $cr8 network disconnect two s1; refuse "gone after disconnect" $cr8 exec s1 ping -c 1 -W 1 s2
  refuse "network in use" $cr8 network rm one
  refuse "a move to a range that is taken" $cr8 network move -f one 10.99.0.0/25; check "changes nothing" $cr8 run --rm --network one test:1 ping -c 1 -W 2 s1
  refuse "a move with a fixed address in it" $cr8 network move -f two 10.98.0.0/24; refuse "the default network does not move" $cr8 network move -f bridge
  check "network move" $cr8 network move -f one 10.97.0.0/24; has "new addresses" "$($cr8 exec s1 hostname -i)" '10\.97\.0\.'
  check "names and aliases stay" $cr8 run --rm --network one test:1 ping -c 1 -W 2 other; same "nothing is left of the move" "$($cr8 network ls -q | wc -l)" 5
  serve='while :; do printf "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nnamed\n" | nc -l -p 3000 >>/seen; done'
  $cr8 run -d --name By_Name --network one --label cr8.port=3000 test:1 sh -c "$serve" >/dev/null; $cr8 run -d --name mute --network one test:1 >/dev/null
  # nc serves one visitor and is gone for a moment before the next, so a 502 is asked again.
  by() { local r; for _ in 1 2 3 4 5; do r=$(curl -s -m 8 -o body.txt -w '%{http_code}' "$@"); [ "$r" = 502 ] || break; sleep .2; done; printf %s "$r"; }
  same "names are off at first" "$(by http://127.0.0.1/)" 000; check "names on" $cr8 names on; has "lists them" "$(cat out.txt)" 'http://by-name.localhost +By_Name +3000'
  same "a container by its name, with no published port" "$(by -H 'Host: by-name.localhost' http://127.0.0.1/) $(cat body.txt)" "200 named"
  has "the program sees the name" "$($cr8 exec By_Name cat /seen)" 'by-name.localhost'
  same "no such name, no known port, another site's name" "$(by -H 'Host: nope.localhost' http://127.0.0.1/) $(by -H 'Host: mute.localhost' http://127.0.0.1/) $(by -H 'Host: evil.example' http://127.0.0.1/)" "404 502 421"
  same "other websites may link to it, but not call it" "$(by -H 'Host: by-name.localhost' -H 'Sec-Fetch-Site: cross-site' -H 'Sec-Fetch-Mode: cors' http://127.0.0.1/) $(by -H 'Host: by-name.localhost' -H 'Sec-Fetch-Site: cross-site' -H 'Sec-Fetch-Mode: navigate' http://127.0.0.1/)" "403 200"
  refuse "a container that wants the same port" $cr8 run --rm -p 80:80 test:1 true; has "says who has it" "$(cat out.txt)" 'names off'
  check "another port" $cr8 names on --port 8055; same "leaves the first" "$(by http://127.0.0.1/) $(by -H 'Host: by-name.localhost' http://127.0.0.1:8055/)" "000 200"
  check "names off" $cr8 names off; same "closed" "$(by http://127.0.0.1:8055/)" 000; $cr8 rm -f By_Name mute >/dev/null
  same "container network" "$($cr8 run --rm --network container:web test:1 hostname -i)" "$($cr8 exec web hostname -i)"
  same "host network" "$($cr8 run --rm --network host test:1 sh -c 'ls /sys/class/net | wc -l')" "$(ip -br link | wc -l)"
  same "no network" "$($cr8 run --rm --network none test:1 ls /sys/class/net)" lo
  has "hosts file" "$($cr8 run --rm --add-host x:1.2.3.4 -h me test:1 cat /etc/hosts)" '1.2.3.4'
  python3 -m http.server -d /sys/fs/cgroup/init 7070 >/dev/null 2>&1 & web=$!; until_ok curl -sf http://127.0.0.1:7070/
  check "host.docker.internal" $cr8 run --rm test:1 wget -qO /dev/null -T 3 http://host.docker.internal:7070/
  has "one's own host.docker.internal" "$($cr8 run --rm --add-host host.docker.internal:9.9.9.9 test:1 grep -c internal /etc/hosts)" '^1$'; kill $web
  has "network list" "$($cr8 network ls --format '{{.Name}}' | tr '\n' ' ')" 'bridge.*one.*two|bridge.*two.*one'
  $cr8 rm -f $($cr8 ps -aq) >/dev/null; check "network prune" $cr8 network prune -f; same "only the default networks left" "$($cr8 network ls -q | wc -l)" 3
  $cr8 engine stop; same "no bridges left" "$(ip -br link | grep -c '^cr8-\|^veth')" 0; same "no firewall rules left" "$(iptables-save | grep -c CR8)$(ip rule | grep -c 2375)" 00
  has "engine starts again" "$($cr8 run --rm test:1 hostname -i)" '^10\.'
}

files() {
  $cr8 run -d --name cc test:1 sh -c 'mkdir -p /d/sub; echo one >/d/f; ln -s f /d/l; echo two >/d/sub/g; exec sleep 1000' >/dev/null; sleep .3
  mkdir -p new; cd new; n=$(date +%N); $cr8 cp cc:/d "o$n" >/dev/null; same "cp a folder out" "$(cat o$n/f o$n/l o$n/sub/g | tr '\n' ' ')" "one one two "
  mkdir "p$n"; $cr8 cp cc:/d/. "p$n" >/dev/null; same "cp the contents" "$(ls "p$n" | tr '\n' ' ')" "f l sub "
  $cr8 cp cc:/d/f - | tar -xO >out.txt; same "cp to a stream" "$(cat out.txt)" one
  echo new >in.txt; $cr8 cp in.txt cc:/d/f 2>/dev/null; $cr8 cp "p$n" cc:/x 2>/dev/null; same "cp in" "$($cr8 exec cc cat /d/f /x/sub/g | tr '\n' ' ')" "new two "
  $cr8 cp "p$n" cc:/d 2>/dev/null; check "cp into a folder" $cr8 exec cc test -f "/d/p$n/f"
  refuse "cp of nothing" $cr8 cp cc:/nope .
  $cr8 exec cc ln -s /etc /d/evil; echo mine >hosts.txt; $cr8 cp hosts.txt cc:/d/evil/marker 2>/dev/null; [ ! -e /etc/marker ] && ok "links stay inside the container" || bad "cp left the container"
  has "diff" "$($cr8 diff cc)" 'A /d/f'
  $cr8 export cc | tar -t >out.txt; same "export" "$(grep -cE '^(\./)?(d/f|bin/busybox)$' out.txt)" 2
  $cr8 commit -c 'ENV Z=3' -m note cc mine:1 >/dev/null; same "commit" "$($cr8 run --rm mine:1 sh -c 'cat /d/f; echo $Z' | tr '\n' ' ')" "new 3 "

  mkdir -p host; echo h >host/f; same "bind mount" "$($cr8 run --rm -v "$PWD/host:/h" test:1 sh -c 'cat /h/f; echo back >/h/g')$(cat host/g)" hback
  mkdir -p /run/mine/sub; echo h >/run/mine/f; chown -R 1000:1000 /run/mine; own="$cr8 run --rm --label cr8.own-files=true -v /run/mine:/h"
  same "own files look like the container's" "$($own test:1 sh -c 'stat -c %u /h/f; touch /h/new; mkdir /h/dir; chown 77 /h/dir' | tr '\n' ' ')$(stat -c %u:%g /run/mine/new | tr '\n' ' ')$(stat -c %u /run/mine/dir)" "0 1000:1000 77"
  same "own files with another user" "$($own -u 33:44 test:1 touch /h/web; stat -c %u:%g /run/mine/web)" 1000:1000
  same "without it they belong to root" "$($cr8 run --rm -v /run/mine:/h -v /run/mine/made/deep:/x test:1 touch /h/plain; stat -c %u /run/mine/plain /run/mine/made/deep | tr '\n' ' ')" "0 1000 "
  refuse "read-only mount" $cr8 run --rm -v "$PWD/host:/h:ro" test:1 touch /h/x
  printf 'FROM test:1\nRUN mkdir /data && echo seed >/data/s && chown 5:6 /data\nVOLUME /data\n' | $cr8 build -q -t vol - >/dev/null
  same "new volumes get the image's files" "$($cr8 run --rm -v fresh:/data vol sh -c 'cat /data/s; stat -c %u:%g /data' | tr '\n' ' ')" "seed 5:6 "
  $cr8 run --name anon vol true; same "volume of an image" "$($cr8 inspect -f '{{len .Mounts}}' anon)" 1; $cr8 rm -v anon >/dev/null
  same "volumes from" "$($cr8 run -d --name src -v fresh:/data test:1 >/dev/null; $cr8 run --rm --volumes-from src test:1 cat /data/s)" seed

  edit() { curl -s --unix-socket $CR8_SOCKET -d "$2" "http://x/_cr8/containers/$1/edit"; }
  $cr8 run -d --name ed -e A=1 -p 7001:80 -v fresh:/data -v "$PWD/host:/h" -v /anon test:1 >/dev/null; $cr8 exec ed sh -c 'echo inside >/kept; echo x >/anon/f'; id=$($cr8 inspect -f '{{.Id}}' ed)
  same "edit a container" "$(edit ed '{"Env":["B=2"],"PortBindings":{"80/tcp":[{"HostPort":"7002"}]},"Binds":["fresh:/moved:ro","/run/made-by-edit:/new"]}')" '"ok"'
  same "it has the new settings and the old files" "$($cr8 exec ed sh -c 'echo $A$B; cat /moved/s /kept /anon/f; ls -d /data /h /new 2>/dev/null' | tr '\n' ' ')$($cr8 port ed)$([ $($cr8 inspect -f '{{.Id}}' ed) = $id ] && echo " same")" "2 seed inside x /data /h /new 80/tcp -> 0.0.0.0:7002 same"
  edit ed '{"RestartPolicy":{"Name":"on-failure"}}' >/dev/null; same "edit when it restarts" "$($cr8 inspect -f '{{.HostConfig.RestartPolicy.Name}}' ed)" on-failure
  has "an edit that cannot work changes nothing" "$(edit ed '{"Env":[],"Binds":["/dev/null:/etc"]}')$($cr8 exec ed sh -c 'echo B$B')" 'not changed.*old settings again.*B2'
  has "an edit with mistakes" "$(edit ed '{"PortBindings":{"x":[{}]}}')$($cr8 exec ed sh -c 'echo B$B')" 'invalid port.*B2'
  $cr8 save mine:1 test:1 -o all.tar; check "save" test -s all.tar; $cr8 rm -f cc >/dev/null; $cr8 rmi mine:1 >/dev/null; has "load" "$($cr8 load -i all.tar)" 'mine:1'
  same "loaded image works" "$($cr8 run --rm mine:1 cat /d/f)" new
  python3 "$src/tests/registry.py" 5000 & reg=$!; until_ok curl -sf http://127.0.0.1:5000/v2/
  $cr8 tag mine:1 localhost:5000/team/mine:1; check "push" $cr8 push localhost:5000/team/mine:1; id=$($cr8 images -q --no-trunc localhost:5000/team/mine:1)
  $cr8 rmi localhost:5000/team/mine:1 mine:1 >/dev/null; check "pull" $cr8 pull localhost:5000/team/mine:1
  same "pulled image works" "$($cr8 run --rm localhost:5000/team/mine:1 cat /d/f) $($cr8 images -q --no-trunc localhost:5000/team/mine:1)" "new $id"
  new() { printf 'FROM test:1\nENV V=%s\nLABEL org.opencontainers.image.version=%s\nVOLUME /data\nCMD %s\n' "$1" "$1" "$2" | $cr8 build -q -t localhost:5000/app:1 - >/dev/null && $cr8 push -q localhost:5000/app:1 >/dev/null; }
  new 1 'echo one >>/data/log; sleep 999'; $cr8 rmi localhost:5000/app:1 >/dev/null; $cr8 run -d --name up -e MINE=x -v updata:/data -v "$PWD/host:/h" localhost:5000/app:1 >/dev/null; $cr8 exec up sh -c 'echo inside >/own'; id=$($cr8 inspect -f '{{.Id}}' up)
  has "nothing newer" "$($cr8 upgrade)" 'up +localhost:5000/app:1 +up to date'; has "one that was built here" "$($cr8 create --name built test:1 >/dev/null; $cr8 upgrade)" 'built +test:1 +made here'
  new 2 'echo two >>/data/log; sleep 999'; $cr8 rmi localhost:5000/app:1 >/dev/null 2>&1; has "a newer image" "$($cr8 upgrade)" 'up .*has a newer image'
  same "asking changes nothing" "$($cr8 exec up sh -c 'echo $V')" 1; check "upgrade" $cr8 upgrade up; has "says what is not part of it" "$(cat out.txt)" "Folders of your computer.*$PWD/host"
  same "the new image, the same container" "$($cr8 exec up sh -c 'echo $V $MINE $(cat /data/log) $(ls /own 2>&1 | grep -c "No such")')$([ "$($cr8 inspect -f '{{.Id}}' up)" = "$id" ] && echo " same")" "2 x one two 1 same"
  has "can go back" "$($cr8 upgrade)" 'up +localhost:5000/app:1 +up to date; updated .*can go back'; old=$($cr8 images -q --no-trunc -f dangling=true | head -1); refuse "the old image stays while it may be needed" $cr8 rmi -f "$old"; $cr8 image prune -f >/dev/null
  new 3 'sleep 1; echo broken; exit 3'; refuse "an update that does not run" $cr8 upgrade up; has "says why" "$(cat out.txt)" 'code 3.*old image and volumes again'; has "with its last words" "$(cat out.txt)" broken
  same "and everything is as before" "$($cr8 exec up sh -c 'echo $V $MINE $(cat /data/log)')" "2 x one two two"
  new 4 'echo four >>/data/log; sleep 999'; check "upgrade again" $cr8 upgrade --all; $cr8 exec up sh -c 'echo more >>/data/log'; refuse "going back asks first" $cr8 upgrade --undo up
  check "going back" $cr8 upgrade --undo -y up; same "with files and volumes" "$($cr8 exec up sh -c 'echo $V $(cat /data/log)')" "2 one two two two"; has "how it was is saved" "$($cr8 snapshot ls updata)" 'Before going back'
  check "once more, for good" $cr8 upgrade up; check "done" $cr8 upgrade --done up; refuse "then there is no way back" $cr8 upgrade --undo -y up; same "nothing is left over" "$(ls ../data/containers/$id | grep -c 'disk\.')$($cr8 exec up sh -c 'echo " $V"')" "0 4"
  kill $reg; cd ..; $cr8 rm -f $($cr8 ps -aq) >/dev/null; $cr8 snapshot rm updata $($cr8 snapshot ls -q updata) >/dev/null; $cr8 system prune -af --volumes >/dev/null; $cr8 volume rm $($cr8 volume ls -q) >/dev/null
  same "deleting frees the disk" "$(find data/layers data/layers/work -mindepth 1 -maxdepth 1 ! -name "*.json" ! -name base ! -name work | wc -l) $($cr8 images -q | wc -l)" "0 0"
}

build() {
  mkdir -p b/src; cd b; echo x >f; echo 1 >src/a; echo skip >src/skip.log; echo '**/*.log' >.dockerignore
  cat >Dockerfile <<'D'
# comment
ARG BASE=test:1
FROM $BASE AS maker
ARG WHO=nobody
ENV NAME="my app" DIR=/out
WORKDIR $DIR
COPY src/ ./
RUN echo "made by $WHO in $PWD" > who && \
    cp a b
RUN <<EOF
echo from heredoc > doc
EOF

FROM test:1 AS unused
RUN exit 1

FROM test:1
LABEL a=b "c d"="e f"
COPY --from=maker --chown=3:4 /out /app
COPY --chmod=600 f /secret
COPY <<EOF /written
hello
EOF
ADD f /f
RUN --mount=type=cache,target=/cache sh -c 'echo x >>/cache/n; cp /cache/n /n'
USER 3
EXPOSE 80/tcp
HEALTHCHECK --interval=5s CMD true
ENTRYPOINT ["cat"]
CMD ["/app/who", "/app/doc"]
D
  t=$(now); check "build" $cr8 build --build-arg WHO=me -t img:1 .; echo "TIME build: $(since $t)"
  same "built image" "$($cr8 run --rm img:1 | tr '\n' ' ')" "made by me in /out from heredoc "
  same "owner, mode, ignored files" "$($cr8 run --rm -u 0 --entrypoint sh img:1 -c 'stat -c %u:%g /app/a; stat -c %a /secret; ls /app; cat /written' | tr '\n' ' ')" "3:4 600 a b doc who hello "
  id=$($cr8 images -q --no-trunc img:1); t=$(now); $cr8 build --build-arg WHO=me -t img:2 . >out.txt 2>&1; echo "TIME build again: $(since $t)"
  same "everything cached" "$($cr8 images -q --no-trunc img:2)" "$id"; has "says so" "$(cat out.txt)" 'Using cache'
  echo 2 >src/a; $cr8 build --build-arg WHO=me -t img:3 . >out.txt 2>&1; same "changed files are noticed" "$($cr8 run --rm img:3 /app/a)" 2
  check "target" $cr8 build --target maker -t part .; same "target image" "$($cr8 run --rm part sh -c 'echo $NAME; pwd' | tr '\n' ' ')" "my app /out "
  refuse "failing step" $cr8 build --target unused -t no .; has "says which step" "$(cat out.txt)" 'exit 1.*non-zero code: 1'
  refuse "file that is not there" sh -c "printf 'FROM test:1\nCOPY nope /\n' >D2; $cr8 build -f D2 ."
  refuse "no way out of the context" sh -c "printf 'FROM test:1\nCOPY ../../../../etc/passwd /\n' >D2; $cr8 build -f D2 ."
  # Secrets are there while a step runs, and nowhere afterwards.
  printf 'FROM test:1\nRUN --mount=type=secret,id=tok,required=true cp /run/secrets/tok /len && wc -c </len >/n && stat -c %%a /run/secrets/tok >/m && rm /len\nRUN --mount=type=secret,id=KEY,env=MY sh -c "echo ${#MY} >/e"\nRUN --mount=type=ssh sh -c "test -S \$SSH_AUTH_SOCK && echo agent >/s"\n' >D3
  echo hushhush >tok; python3 -c 'import socket,time; s=socket.socket(socket.AF_UNIX); s.bind("/run/agent.sock"); s.listen(); time.sleep(30)' & agent=$!; sleep .3
  KEY=topsecret SSH_AUTH_SOCK=/run/agent.sock check "build with secrets" $cr8 build --secret id=tok,src=tok --secret id=KEY --ssh default -f D3 -t sec . ; kill $agent
  same "secrets reach their steps" "$($cr8 run --rm sec sh -c 'cat /n /m /e /s; ls /run | wc -l' | tr '\n' ' ')" "9 400 9 agent 1 "
  $cr8 save sec | tar -xO | grep -a -c 'hushhush\|topsecret' >out.txt; same "no secret in the image" "$(cat out.txt)$(grep -rl 'hushhush\|topsecret' ../data /run/cr8-secrets 2>/dev/null | wc -l)" 00
  refuse "a secret that is required" $cr8 build --no-cache -f D3 .
  check "image build" $cr8 image build -t img:4 .
  printf 'services:\n  a:\n    build: .\n    command: ["/app/a"]\n' >compose.yaml
  check "compose build" $cr8 compose build; check "compose up --build" $cr8 compose up --build; has "compose output" "$(cat out.txt)" 'a-1 .*2'
  check "compose down" $cr8 compose down
  has "history" "$($cr8 history img:3)" 'COPY'; has "df" "$($cr8 system df)" 'Build Cache'
  check "builder prune" $cr8 builder prune -af; cd ..
  $cr8 rmi -f $($cr8 images -q | sort -u) >/dev/null; $cr8 builder prune -af >/dev/null
  same "nothing left on disk" "$(find data/layers data/layers/work -mindepth 1 -maxdepth 1 ! -name "*.json" ! -name base ! -name work | wc -l) $(ls data/downloads | wc -l)" "0 0"
}

compose() {
  mkdir -p shop/html shop/sub shop/img; cd shop; c="$cr8 compose"; echo page >html/f; echo hidden >key; printf 'WHO=world\nCOUNT=1\n' >.env; echo 'FROM_FILE=yes' >a.env
  printf 'FROM test:1\nARG V=none\nRUN echo "built $V" >/built\nCMD ["sleep","1000"]\n' >img/Dockerfile
  cat >compose.yaml <<'Y'
name: shop
x-base: &base {image: "test:1", init: true}
services:
  db:
    <<: *base
    command: sh -c "echo db starts; sleep 1; touch /ok; exec sleep 1000"
    healthcheck: {test: "test -f /ok", interval: 200ms, start_period: 5s}
    volumes: [data:/data, /nameless]
    networks: {back: {aliases: [store]}}
  setup: {<<: *base, command: ["sh","-c","echo set up > /data/f"], volumes: ["data:/data"], networks: [back], depends_on: {db: {condition: service_healthy}}}
  web:
    <<: *base
    command: ["sh","-c","echo hello $WHO $$HOME; exec sleep 1000"]
    env_file: a.env
    environment: {WHO: "${WHO:-nobody}", MODE: "${MODE:-plain}"}
    ports: ["7200:80", "7201-7202:81-82"]
    volumes: ["./html:/html:ro", "data:/data"]
    networks: [back, front]
    secrets: [key]
    configs: [{source: text, target: /etc/text}]
    ulimits: {nofile: 321}
    deploy: {resources: {limits: {memory: 48M}}}
    depends_on: {setup: {condition: service_completed_successfully}}
  own: {build: {context: img, args: {V: "${COUNT}"}}, init: true, networks: [front], scale: 2}
  tool: {<<: *base, profiles: [dev], command: ["echo","tool"], network_mode: none}
networks: {back: {internal: true}, front: }
volumes: {data: }
secrets: {key: {file: ./key}}
configs: {text: {content: "for ${WHO}"}}
Y
  t=$(now); check "up" $c up -d; echo "TIME compose up, 5 containers, with a build and a 1 s start: $(since $t)"
  same "what runs" "$($c ps --format '{{.Name}} {{.State}}' | sort | tr '\n' ',')" "shop-db-1 running,shop-own-1 running,shop-own-2 running,shop-web-1 running,"
  same "ps -a" "$($c ps -a --format '{{.Service}} {{.ExitCode}}' | grep setup)" "setup 0"
  same "variables, files, secrets, configs" "$($c exec -T web sh -c 'echo $WHO $MODE $FROM_FILE; cat /html/f /data/f /run/secrets/key /etc/text; echo; ulimit -n; cat /sys/fs/cgroup/memory.max' | tr '\n' ' ')" "world plain yes page set up hidden for world 321 50331648 "
  has "a name from the network's aliases" "$($c exec -T web ping -c 1 -W 2 store)" '1 packets received'
  refuse "networks are apart" $c exec -T own ping -c 1 -W 1 db
  same "ports" "$($c port web 80) $($c port web 82)" "0.0.0.0:7200 0.0.0.0:7202"
  has "logs" "$($c logs --no-color web)" '^web-1  \| hello world /root'
  $c logs --clear web; same "logs of one service cleared" "$($c logs web | wc -l) $([ "$($c logs | wc -l)" -gt 0 ] && echo others)" "0 others"
  same "ls" "$($cr8 compose ls -q)" shop
  $c exec -T db sh -c 'echo stays >/nameless/f'; ids() { $c ps -q "$@" | sort | tr '\n' ' '; }
  before=$(ids); check "up again" $c up -d; same "nothing changes without a reason" "$(ids)" "$before"
  web=$(ids web); db=$(ids db); MODE=new check "up with a change" $c up -d; same "only what changed is new" "$([ "$(ids web)" != "$web" ] && [ "$(ids db)" = "$db" ] && $c exec -T web sh -c 'echo $MODE')" new
  check "force" $c up -d --force-recreate db; same "volumes without a name move along" "$([ "$(ids db)" != "$db" ] && $c exec -T db cat /nameless/f)" stays
  check "scale" $c up -d --scale own=3 --no-deps own; same "three of them" "$($c ps -q own | grep -c .)" 3; check "scale down" $c scale own=1; same "one of them" "$($c ps -q own | grep -c .)" 1
  COUNT=2 check "build again" $c up -d --build own; same "with the new image" "$($c exec -T own cat /built)" "built 2"
  same "run" "$($c run --rm -T -e WHO=me web sh -c 'echo $WHO; cat /data/f' 2>/dev/null | tr '\n' ' ')" "me set up "; $c run --rm -T web sh -c 'exit 6' 2>/dev/null; same "run's exit code" $? 6
  same "run with input" "$(echo in | $c run --rm -T --no-deps web cat 2>/dev/null)" in
  same "profiles" "$($c run --rm -T tool 2>/dev/null) $($c --profile dev config --services | grep -c tool)" "tool 1"
  $c exec -T web sh -c 'exit 9'; same "exec's exit code" $? 9
  $c cp html/f db:/copied 2>/dev/null; same "cp" "$($c exec -T db cat /copied)" page
  check "restart" $c restart -t 1 db; check "stop" $c stop -t 1; same "all stopped" "$($c ps -q | grep -c .)" 0; check "start" $c start; same "all back" "$($c ps -q | grep -c .)" 4
  check "pause" $c pause web; check "unpause" $c unpause web; check "kill" $c kill web; check "rm" $c rm -f web; same "web is gone" "$($c ps -aq web | grep -c .)" 0
  sed 's/^  own:.*//' compose.yaml >less.yaml; $c -f less.yaml up -d >out.txt 2>&1; has "tells of orphans" "$(cat out.txt)" 'no longer in the file: shop-own-1'
  $c -f less.yaml up -d --remove-orphans >/dev/null 2>&1; same "deletes orphans" "$($cr8 ps -aq --filter label=com.docker.compose.service=own | grep -c .)" 0
  check "down" $c down -t 1; same "down leaves only volumes" "$($cr8 ps -aq | grep -c .) $($cr8 network ls -q | grep -c .) $($cr8 volume ls -q | grep -c shop_data)" "0 3 1"
  $cr8 volume prune -f >/dev/null; $c up -d db >/dev/null 2>&1; $c up -d --force-recreate db >/dev/null 2>&1
  check "down -v" $c down -v; same "and -v takes that too" "$($cr8 volume ls -q | grep -c .)" 0
  same "config can be read again" "$($c config >again.yaml && $c -f again.yaml config | cmp - again.yaml && echo yes)" yes

  mkdir -p ../two; cd ../two
  cat >compose.yaml <<'Y'
services:
  job: {image: "test:1", command: ["sh","-c","echo working; sleep 1; exit 4"], depends_on: [side]}
  side: {image: "test:1", init: true, command: ["sh","-c","trap 'echo bye; exit 0' TERM; echo aside; while :; do sleep .1; done"]}
Y
  $c up --exit-code-from job >out.txt 2>&1; same "up in front, until one ends" $? 4; has "shows both" "$(sort out.txt)" 'job-1 +\| working'; has "to the end" "$(cat out.txt)" 'side-1 +\| bye'
  (sleep 2; pkill -INT -f 'compose up side') & timeout 20 $c up side >out.txt 2>&1; same "Ctrl+C stops" "$? $($c ps -q | grep -c .)" "130 0"; has "in peace" "$(cat out.txt)" 'side-1 +\| bye'
  $c down >/dev/null 2>&1
  printf 'services:\n  bad: {image: "test:1", command: ["false"]}\n  after: {image: "test:1", depends_on: {bad: {condition: service_completed_successfully}}}\n' >compose.yaml
  refuse "what it needs has failed" $c up -d; has "says why" "$(cat out.txt)" 'service after did not start: two-bad-1 ended with code 1'; same "and did not start it" "$($cr8 ps -aq --filter label=com.docker.compose.service=after | grep -c .)" 0; $c down >/dev/null 2>&1
  printf 'services:\n  shaky: {image: "test:1", init: true, restart: on-failure, command: ["sh","-c","test -e /once || { touch /once; exit 1; }; exec sleep 1000"], healthcheck: {test: "true", interval: 200ms}}\n  after: {image: "test:1", init: true, depends_on: {shaky: {condition: service_healthy}}}\n' >compose.yaml
  check "waits for one that comes back" $c up -d; $c down -t 1 >/dev/null 2>&1
  printf 'services:\n  a: {image: "test:1", init: true, volumes: ["/dev/null:/etc"]}\n' >bad.yaml; printf 'services:\n  a: {image: "test:1", init: true}\n' >compose.yaml
  $c up -d >/dev/null 2>&1; id=$($c ps -q); $c -f bad.yaml up -d >out.txt 2>&1; same "a failed change is an error" $? 1
  $c up -d >/dev/null 2>&1; same "and the way back" "$($c ps --format '{{.Name}} {{.State}}')" "two-a-1 running"; $c down >/dev/null 2>&1; cd ..
  same "nothing is left" "$($cr8 ps -aq | grep -c .) $($cr8 network ls -q | grep -c .)" "0 3"
}

watch() {
  mkdir -p hot/web hot/api hot/live; cd hot; c="$cr8 compose"
  serve='while :; do { printf "HTTP/1.0 200 OK\\r\\nContent-Type: text/html\\r\\n\\r\\n"; cat /page; } | nc -l -p 80 >/dev/null; done'
  printf 'FROM test:1 AS maker\nCOPY page /in\nRUN tr a-z A-Z </in >/out; dd if=/dev/urandom of=/big bs=1M count=3 2>/dev/null\nFROM test:1\nCOPY --from=maker /out /page\nCMD %s\n' "[\"sh\",\"-c\",\"$(sed 's/"/\\"/g' <<<"$serve")\"]" >web/Dockerfile
  echo one >web/page; echo '*.log' >web/.dockerignore; printf 'FROM test:1\nCOPY v /v\nCMD ["sleep","1000"]\n' >api/Dockerfile; echo 1 >api/v; echo a >live/f
  cat >compose.yaml <<'Y'
services:
  web: {build: web, init: true, ports: ["7300:80"]}
  api: {build: api, init: true, scale: 2, environment: {M: "${M:-m}"}}
  live: {image: "test:1", init: true, command: ["sh","-c","date +%s%N >/began; exec sleep 1000"], develop: {watch: [{path: live, action: sync, target: /live, ignore: ["*.no"]}, {path: conf, action: sync+restart, target: /conf}]}}
Y
  soon() { local n=$1; shift; until_ok "$@" && ok "$n" || bad "$n"; }
  # The page's server takes one visitor at a time and is away for a moment after each, so an empty answer means: ask again.
  page() { local p; for _ in $(seq 10); do p=$(curl -s -m 2 -H 'Accept: text/html' "http://127.0.0.1:$1/") && [ -n "$p" ] && break; sleep .1; done; echo "$p"; }; sees() { [ "$(page 7300)" = "$1" ]; }; inside() { [ "$($c exec -T "$1" cat "$2" 2>/dev/null)" = "$3" ]; }
  check "hot reload starts" $c watch -d --every 200ms --page 7400:7300; until_ok sees ONE; same "the first version" "$(page 7300)" ONE
  has "status" "$($c watch --status)" 'every 200 ms'; has "the page reloads itself" "$(page 7400)" 'ONE.*_cr8/reload.js|_cr8/reload.js'
  changed() { curl -s "http://127.0.0.1:7400/_cr8/changed"; }; v=$(changed | grep -o '"version":[0-9]*'); api=$($c ps -q api | sort)
  t=$(now); echo two >web/page; until_ok sees TWO; same "a change shows" "$(page 7300)" TWO; echo "TIME from saving a file to seeing it, build included: $(since $t)"
  newer() { [ "$(changed | grep -o '"version":[0-9]*')" != "$v" ]; }; soon "the browser is told" newer
  same "others keep running" "$($c ps -q api | sort)" "$api"
  web=$($c ps -q web); echo x >web/x.log; sleep 1; same "ignored files change nothing" "$($c ps -q web)" "$web"
  echo 'RUN exit 3' >>web/Dockerfile; broken() { changed | grep -q 'code: 3'; }; soon "a broken build is shown" broken
  same "and the old version runs on" "$(page 7300) $($c ps -q web)" "TWO $web"; sed -i.bak '$d' web/Dockerfile; echo three >web/page; until_ok sees THREE; same "until it is repaired" "$(page 7300)$(changed | grep -o '"problem":""')" 'THREE"problem":""'
  $c watch -d --every 1h --page 7400:7300 >/dev/null; echo asked >web/page; sleep 1; check "building at once" $c watch --now; until_ok sees ASKED; same "without waiting for the timer" "$(page 7300)" ASKED
  has "status of all projects" "$($cr8 compose watch --status --all --format json)" '"Every":3600.0,.*"On":true,"Page":\["7400:7300"\],.*"Project":"hot"'; $c watch -d --every 200ms --page 7400:7300 >/dev/null
  r=0; for i in 1 2 3 4 5; do $c watch -d --every 200ms --page 7400:7300 >again.txt 2>&1 || { r=1; cat again.txt; }; done; same "starts again and again with the same address" "$r $(page 7400 | grep -c reload.js)" "0 1"
  $c watch -d --every 200ms --page 7300 >/dev/null; has "or at the port it always had" "$(page 7300; $c watch --status)" 'ASKED.*_cr8/reload.js|_cr8/reload.js'; has "which status says" "$($c watch --status)" 'http://localhost:7300'
  v=$(curl -s "http://127.0.0.1:7300/_cr8/changed" | grep -o '"version":[0-9]*'); echo here >web/page; sees2() { page 7300 | grep -q HERE && [ "$(curl -s "http://127.0.0.1:7300/_cr8/changed" | grep -o '"version":[0-9]*')" != "$v" ]; }; soon "it reloads there too" sees2
  pkill -9 -f 'watch --no-up --token'; sleep .5; same "after a crash the port works as before" "$(page 7300)" HERE; $c watch -d --every 200ms --page 7400:7300 >/dev/null
  echo 2 >api/v; both() { [ "$(for i in 1 2; do $c exec -T --index $i api cat /v; done | tr -d '\n')" = 22 ]; }; soon "every copy of a service is new" both
  live=$($c ps -q live); began=$($c exec -T live cat /began); mkdir -p live/sub; echo b >live/sub/g; until_ok inside live /live/sub/g b; same "files are copied without a restart" "$($c exec -T live cat /live/sub/g) $($c exec -T live cat /began)" "b $began"
  rm live/sub/g; gone() { ! $c exec -T live test -e /live/sub/g; }; soon "and deleted" gone
  mkdir conf; echo c >conf/c; restarted() { inside live /conf/c c && [ "$($c exec -T live cat /began)" != "$began" ]; }; soon "or with a restart" restarted; same "of the same container" "$($c ps -q live)" "$live"
  echo 'M=new' >.env; variable() { [ "$($c exec -T api sh -c 'echo $M')" = new ]; }; soon "a changed .env counts too" variable
  r=0; for i in 1 2 3 4; do echo "race$i" >web/page; sleep .$((i + 1)); $c up -d --no-build --force-recreate -t 0 >race.txt 2>&1 || { r=1; cat race.txt; }; done; until_ok sees RACE4; same "up at the same time gets along with it" "$r $(page 7300) $($c ps -aq | grep -c .)" "0 RACE4 4"
  images=$($cr8 images -aq | sort -u | wc -l); layers() { $cr8 system df --format '{{.Type}} {{.TotalCount}}' | tr '\n' ' '; }; $c watch -d --every 100ms --page 7400:7300 >/dev/null; before=$(layers)
  for i in 1 2 3 4 5; do echo "again$i" >web/page; until_ok sees "AGAIN$i"; done; same "five versions" "$(page 7300)" AGAIN5; sleep .5
  same "leave nothing behind" "$(layers)" "$before"; has "another timer is remembered" "$($c watch --status)" 'every 100 ms'
  check "stop" $c watch --stop; sleep 1.5; has "off" "$($c watch --status)" Off; echo four >web/page; sleep 1; same "nothing happens any more" "$(page 7300)" AGAIN5
  $c up -d --watch >/dev/null 2>&1; until_ok sees FOUR; same "up -d --watch" "$(page 7300)" FOUR; $c down -t 1 >/dev/null 2>&1; sleep 1.5; has "down ends it" "$($c watch --status)" Off
  $c up --watch >up.txt 2>&1 & up=$!; until_ok sees FOUR; echo five >web/page; until_ok sees FIVE; kill -INT $up; wait $up; same "up --watch, and Ctrl+C" "$? $($c ps -q | wc -l | tr -d ' ')" "130 0"; $c down >/dev/null 2>&1; cd ..
}

snapshot() {
  $cr8 run -d --name db -p 7600:80 -v pg:/d test:1 sh -c '[ -f /d/v ] || echo one >/d/v; [ -f /d/big ] || head -c 5000000 /dev/urandom >/d/big; echo start >>/d/log; exec sleep 1000' >/dev/null; until_ok $cr8 exec db test -f /d/log
  in_db() { $cr8 exec db sh -c "$1"; }
  in_db 'mkdir -m 700 /d/sub; chown 5:6 /d/sub; ln -s v /d/l; ln /d/v /d/twin'
  refuse "nothing to go back to" $cr8 snapshot restore pg -y; has "a volume that is not there" "$($cr8 snapshot save nope 2>&1)" 'no volume and no container called nope'
  has "save" "$($cr8 snapshot save pg before the change)" 'Saved pg as [0-9]{14}'; same "it runs on" "$($cr8 inspect -f '{{.State.Status}}' db)" running
  in_db 'echo two >/d/v; rm /d/l; echo x >/d/new; chmod 755 /d/sub'
  has "by the container's name, and only what is new" "$($cr8 snapshot save db)" 'Saved pg as .* are new'; same "unchanged files are kept once" "$($cr8 snapshot ls pg --format '{{.New}}' | head -1 | awk '{print ($1 < 100)}')" 1
  same "the list" "$($cr8 snapshot ls pg --format '{{.Name}}' | tr '\n' ',')" ',before the change,'
  refuse "asks first" $cr8 snapshot restore pg </dev/null; same "and changes nothing" "$(in_db 'cat /d/v')" two
  has "go back" "$($cr8 snapshot restore pg -y before the change)" 'pg is as it was on .*To undo this'
  same "everything is as before" "$(in_db 'cat /d/v /d/l /d/twin; ls /d/new 2>/dev/null; stat -c "%a %u:%g" /d/sub; stat -c %h /d/v; wc -l </d/log' | tr '\n' ' ')" "one one one 700 5:6 2 2 "
  same "what was there is kept" "$($cr8 snapshot ls pg --format '{{.Name}}' | head -1)" "Before going back"; $cr8 snapshot restore pg "Before going back" -y >/dev/null; same "and can be had again" "$(in_db 'cat /d/v /d/new' | tr '\n' ' ')" "two x "
  in_db 'echo three >/d/v'; $cr8 snapshot restore pg "before the change" -y >/dev/null; same "changes do not reach into a snapshot" "$(in_db 'cat /d/v')" one
  for i in 1 2 3; do $cr8 snapshot restore pg -y >/dev/null; done; same "only the last three of its own stay" "$($cr8 snapshot ls pg --format '{{.Own}}' | grep -c true)" 3
  $cr8 pause db >/dev/null; $cr8 snapshot save pg paused >/dev/null; same "a paused one stays paused" "$($cr8 inspect -f '{{.State.Status}}' db)" paused; $cr8 unpause db >/dev/null
  $cr8 run -d --rm --name gone -v pg:/d test:1 >/dev/null; has "never deletes a container with --rm" "$($cr8 snapshot restore pg -y 2>&1)" 'started with --rm'; same "which runs on" "$($cr8 ps -q --filter name=gone --filter name=db | wc -l | tr -d ' ')" 2
  $cr8 rm -f db gone >/dev/null; $cr8 volume rename pg data; same "snapshots go along with a new name" "$($cr8 snapshot ls data -q | wc -l | tr -d ' ') $($cr8 snapshot ls -q | wc -l | tr -d ' ')" "6 6"
  $cr8 volume rm data >/dev/null; has "clean knows snapshots without a volume" "$(echo n | $cr8 clean --volumes 2>&1)" 'snapshot .*data, 20'
  $cr8 snapshot restore data "before the change" -y >/dev/null; same "a deleted volume comes back" "$($cr8 run --rm -v data:/d test:1 cat /d/v)" one
  has "delete" "$($cr8 snapshot rm data paused)" '^[0-9]{14}$'; refuse "it is gone" $cr8 snapshot restore data paused -y; $cr8 snapshot rm data $($cr8 snapshot ls data -q) >/dev/null; same "nothing is left" "$(ls -A data/snapshots | wc -l)" 0
  $cr8 volume rm data >/dev/null
  has "backups are off at first" "$($cr8 backup)" 'No backups are made'; refuse "a folder that is not there" $cr8 backup on "$dir/nowhere"; refuse "not among the volumes themselves" $cr8 backup on "$dir/data/volumes"
  mkdir -p saves; check "backups on" $cr8 backup on saves --every 12h --keep 2 --skip unwanted; has "says how" "$(cat out.txt)" "$dir/saves every 12 hours, and the newest 2 stay"
  $cr8 run -d --name bk -v pg:/d -v unwanted:/u -v /anon test:1 sh -c 'echo one >/d/v; mkdir -m 710 /d/sub; ln -s v /d/l; chown -R 5:6 /d; chmod 700 /d; exec sleep 1000' >/dev/null; until_ok $cr8 exec bk test -h /d/l; sleep .2
  check "now" $cr8 backup now; has "one of each volume with a name" "$(cat out.txt | tr '\n' ' ')" 'pg +20[0-9: -]+ +1 .*unwanted +never +0'; same "a plain archive" "$(tar -xzOf saves/pg/*.tar.gz v)" one; same "for nobody else to read" "$(stat -c %a saves/pg/*.gz)" 600
  same "and no snapshot stays behind" "$($cr8 snapshot ls -q pg 2>/dev/null | wc -l)" 0; echo mine >"saves/pg/pg my own.tar.gz"; first=$($cr8 backup ls -q pg)
  $cr8 exec bk sh -c 'echo two >/d/v; rm /d/l; chmod 755 /d'; sleep 1; $cr8 backup now pg >/dev/null; refuse "putting back asks first" $cr8 backup restore pg
  check "restore the first" $cr8 backup restore pg -y "$first"; same "everything is as it was, also the top folder" "$($cr8 exec bk sh -c 'cat /d/v /d/l; stat -c "%a %u:%g" /d /d/sub' | tr '\n' ' ')" "one one 700 5:6 710 5:6 "; has "how it was is kept" "$($cr8 snapshot ls pg --format '{{.Name}}' | tr '\n' ',')" '^Before going back,$'
  sleep 1; $cr8 backup now pg >/dev/null; same "only the newest stay, and files of others" "$($cr8 backup ls -q pg | wc -l) $($cr8 backup ls -q pg | grep -cF "$first") $(ls saves/pg | wc -l)" "2 0 3"
  mv saves away; mkdir saves; refuse "a drive that is not connected" $cr8 backup now; same "nothing is written in its place" "$(ls -A saves | wc -l)" 0; has "says so" "$($cr8 backup; true)" 'connect it'; rmdir saves; mv away saves
  $cr8 rm -fv bk >/dev/null; $cr8 volume rm pg >/dev/null; $cr8 backup restore pg -y >/dev/null; same "brings a deleted volume back" "$($cr8 run --rm -v pg:/d test:1 cat /d/v)" one
  head -c 100 "saves/pg/$($cr8 backup ls -q pg | head -1)" >cut; cat cut >"saves/pg/pg 2030-01-01 00.00.00 UTC.tar.gz"; refuse "a damaged backup" $cr8 backup restore pg -y; same "changes nothing" "$($cr8 run --rm -v pg:/d test:1 cat /d/v)" one
  check "backups off" $cr8 backup off; has "the backups stay" "$($cr8 backup)" 'pg .* 3 '; $cr8 snapshot rm pg $($cr8 snapshot ls pg -q) >/dev/null; $cr8 volume rm pg unwanted >/dev/null; rm -r saves
}

device() {
  $cr8 run -d --name aa test:1 >/dev/null; $cr8 run -d --name bb --user 1000 test:1 >/dev/null
  check "Cr8 takes a device in" $cr8 device add /dev/full --name full; refuse "but not twice under other names" $cr8 device add /dev/full --name more
  refuse "nor what is no device" $cr8 device add /dev/none; refuse "nor the memory" $cr8 device add /dev/mem; refuse "nor a strange name" $cr8 device add /dev/zero --name ../x
  check "two running containers get it" $cr8 device connect full aa bb
  for c in aa bb; do has "$c has it" "$($cr8 exec $c sh -c 'ls -l /dev/cr8/full; echo x >/dev/cr8/full' 2>&1)" 'No space left'; done
  has "the list shows both" "$($cr8 device)" 'full .*plugged in .*aa, bb'
  check "one gives it back" $cr8 device disconnect full aa; refuse "and has it no longer" $cr8 exec aa ls /dev/cr8/full; check "the other keeps it" $cr8 exec bb ls /dev/cr8/full
  $cr8 restart -t 1 bb >/dev/null; check "still there after a restart" $cr8 exec bb ls /dev/cr8/full
  $cr8 rename bb cc; $cr8 restart -t 1 cc >/dev/null; check "and after a rename" $cr8 exec cc ls /dev/cr8/full
  $cr8 create --name early test:1 ls /dev/cr8/full >/dev/null; $cr8 device connect full early >/dev/null; has "there from the first moment" "$($cr8 start -a early 2>&1)" '^/dev/cr8/full'
  $cr8 rm -f cc >/dev/null; $cr8 run -d --name cc test:1 >/dev/null; check "one that is made again has it" $cr8 exec cc ls /dev/cr8/full
  refuse "no such container" $cr8 device connect full nobody; refuse "no such device" $cr8 device connect nothing aa
  stop; start; until_ok $cr8 start aa; $cr8 start cc >/dev/null; check "still there after the engine was restarted" $cr8 exec cc ls /dev/cr8/full
  check "Cr8 lets go of it" $cr8 device rm full; refuse "and nobody has it" $cr8 exec cc ls /dev/cr8/full
  if mknod /dev/plug c 1 5 2>/dev/null; then
    chmod 600 /dev/plug; $cr8 device add /dev/plug >/dev/null; $cr8 device connect dev-plug aa cc >/dev/null; number() { $cr8 exec $1 stat -c %t:%T /dev/cr8/dev-plug 2>&1; }
    same "a program that is not root may use it" "$($cr8 exec --user 1000 aa head -c 3 /dev/cr8/dev-plug | wc -c)" 3
    rm /dev/plug; sleep 3; has "gone when unplugged" "$(number aa)" 'No such file'; has "the list says so" "$($cr8 device)" 'dev-plug .*unplugged'
    mknod /dev/plug c 1 7; sleep 3; same "back when plugged in, with its new number" "$(number aa) $(number cc)" "1:7 1:7"; $cr8 device rm dev-plug >/dev/null; rm /dev/plug
  else echo "SKIP plugging in (needs full root)"; fi
  truncate -s 8M disk.img; loop=$(losetup -f --show disk.img 2>/dev/null)
  if [ -n "$loop" ] && mkfs.ext2 -q "$loop" 2>/dev/null; then
    $cr8 device add "$loop" --name stick >/dev/null; check "a drive for two containers" $cr8 device connect stick aa cc; $cr8 exec aa sh -c 'echo hi >/media/stick/f'; same "both see its files" "$($cr8 exec cc cat /media/stick/f)" hi
    $cr8 exec -d cc sh -c 'cd /media/stick; exec sleep 100'; sleep .3; has "not let go while in use" "$($cr8 device rm stick 2>&1)" 'still in use'
    $cr8 rm -f cc >/dev/null; check "let go" $cr8 device rm stick; has "and unmounted" "$(grep -c "^$loop " /proc/self/mounts)" '^0'; refuse "the folder is gone" $cr8 exec aa ls /media/stick
  else echo "SKIP a drive (needs full root)"; fi; [ -z "$loop" ] || losetup -d "$loop"
  has "no graphics card here" "$($cr8 create --gpus 'device=GPU-none' test:1 2>&1)" 'there is no graphics card GPU-none'
  # A card that only looks like one: what NVIDIA's driver says, and its files.
  if [ ! -e /dev/nvidia0 ] && mount -t tmpfs none /proc/driver 2>/dev/null && mknod /dev/nvidia0 c 1 5 2>/dev/null; then
    mkdir -p /proc/driver/nvidia/gpus/0000:01:00.0 /run/opengl-driver/lib; printf 'Model: \t Test Card\nGPU UUID: \t GPU-one\nDevice Minor: \t 0\n' >/proc/driver/nvidia/gpus/0000:01:00.0/information
    echo library >/run/opengl-driver/lib/libcuda.so.1.0; ln -s libcuda.so.1.0 /run/opengl-driver/lib/libcuda.so.1
    has "a graphics card is listed" "$($cr8 device)" 'gpu:0000:01:00.0 +Test Card +graphics'
    same "--gpus all" "$($cr8 run --rm --gpus all test:1 sh -c 'stat -c %t:%T /dev/nvidia0; cat /usr/lib/libcuda.so.1')" "$(printf '1:5\nlibrary')"
    same "by its own name" "$($cr8 run --rm --gpus '"device=GPU-one"' test:1 cat /usr/lib/libcuda.so.1)" library; has "not more than there are" "$($cr8 create --gpus 2 test:1 2>&1)" 'there is one'
    refuse "nobody changes the driver's files" $cr8 run --rm --gpus all test:1 sh -c 'echo x >/usr/lib/libcuda.so.1'; same "which are as before" "$(cat /run/opengl-driver/lib/libcuda.so.1)" library
    $cr8 device add gpu:0000:01:00.0 --name card >/dev/null; $cr8 run -d --name dd test:1 >/dev/null; check "two running containers share it" $cr8 device connect card aa dd
    same "both have it" "$($cr8 exec aa cat /usr/lib/libcuda.so.1) $($cr8 exec dd head -c 1 /dev/cr8/card | wc -c)" "library 1"; $cr8 device rm card >/dev/null; refuse "and give it back" $cr8 exec aa ls /usr/lib/libcuda.so.1; refuse "all of it" $cr8 exec dd ls /dev/nvidia0
    mkdir -p gp; printf 'services:\n  ai:\n    image: test:1\n    command: cat /usr/lib/libcuda.so.1\n    deploy: {resources: {reservations: {devices: [{driver: nvidia, count: 1, capabilities: [gpu]}]}}}\n' >gp/compose.yml
    has "a compose file asks for one" "$($cr8 compose -f gp/compose.yml up 2>&1)" library; $cr8 compose -f gp/compose.yml down >/dev/null 2>&1; umount /proc/driver; rm /dev/nvidia0
  else echo "SKIP a graphics card (needs full root)"; fi
  root=$(findmnt -no SOURCE /etc/hosts 2>/dev/null | sed 's/\[.*//'); if [ -b "$root" ]; then $cr8 device add "$root" --name own >/dev/null; has "never a drive of the computer itself" "$($cr8 device connect own aa 2>&1)" 'belongs to this computer itself'; $cr8 device rm own >/dev/null; fi
}

github() {
  export CR8_GITHUB=http://localhost:7500 GIT_CONFIG_GLOBAL=$dir/gitconfig; printf '[user]\nname=t\nemail=t@t\n[init]\ndefaultBranch=main\n[safe]\ndirectory=*\n' >gitconfig; rm -rf hub mine code .cr8
  serve='CMD ["sh","-c","while :; do { printf \"HTTP/1.0 200 OK\\r\\n\\r\\n\"; cat /page; } | nc -l -p 80 >/dev/null; done"]'
  mkdir -p mine/site mine/notes mine/shop hub/me hub/team
  printf 'FROM test:1\nCOPY page /page\nEXPOSE 80\n%s\n' "$serve" | tee mine/site/Dockerfile >mine/shop/Dockerfile; echo ONE >mine/site/page; echo SHOP >mine/shop/page; echo hi >mine/notes/README
  printf 'services: {web: {build: ., ports: ["${PORT}:80"]}}\n' >mine/shop/compose.yaml; echo PORT=7501 >mine/shop/.env.example
  publish() { (cd "mine/$1" && { [ -d .git ] || git init -q; } && git add -A && git commit -qm x && { [ -d "$dir/hub/$2/$1.git" ] || git init -q --bare "$dir/hub/$2/$1.git"; } && git push -q "$dir/hub/$2/$1.git" main && git -C "$dir/hub/$2/$1.git" update-server-info); }
  mkdir -p mine/parts/web mine/parts/docs mine/desk mine/hello; cp mine/site/* mine/parts/web/; echo PART >mine/parts/web/page; echo '{"devDependencies":{"electron":"1"}}' >mine/desk/package.json; echo HELLO >mine/hello/index.html; echo PASS=1 >mine/hello/.env
  publish site me; publish notes me; publish parts me; publish desk me; publish hello me; publish shop team
  # A stand-in for nginx, whose name the Dockerfile for a web page says.
  mkdir -p nginx; printf 'FROM test:1\n%s\n' "$serve" | sed 's|/page;|/usr/share/nginx/html/index.html;|' >nginx/Dockerfile; $cr8 build -q -t nginx:alpine nginx >/dev/null
  python3 "$src/tests/github.py" 7500 "$dir/hub" & hub=$!; until_ok curl -s http://127.0.0.1:7500/
  page() { local p; for _ in $(seq 20); do p=$(curl -s -m 2 "http://127.0.0.1:$1/") && [ -n "$p" ] && break; sleep .1; done; echo "$p"; }
  refuse "no list without a login" $cr8 github repos
  same "a wrong token" "$(echo bad | $cr8 github login --token-stdin 2>&1)" 'cr8: GitHub does not accept this login, or no longer. Run: cr8 github login'
  has "signing in with the browser" "$(CR8_GITHUB_APP=app $cr8 github login --browser 2>&1)" 'type this code: ABCD-1234'; $cr8 github logout >/dev/null
  has "signing in with a token" "$(echo good | $cr8 github login --token-stdin)" 'Connected to GitHub as me'; same "only you can read it" "$(stat -c %a .cr8/github.json)" 600
  same "the list, and what can run" "$($cr8 github repos --format '{{.Name}} {{.Kind}}' | sort | tr '\n' ',')" 'me/desk ,me/hello guess,me/notes ,me/parts guess,me/site dockerfile,team/shop compose,'
  has "asks for a folder first" "$($cr8 github run site 2>&1 </dev/null)" 'choose a folder'; $cr8 github folder code >/dev/null
  has "clone, build and run with one command" "$($cr8 github run site 2>&1)" 'me/site runs: http://localhost:8080'; same "and it answers" "$(page 8080)" ONE
  same "the login is not in the clone" "$(grep -rc good code/site/.git/config)" 0
  echo TWO >mine/site/page; publish site me; $cr8 github run me/site >out.txt 2>&1; same "again gets what is new, at the same address" "$(page 8080)" TWO
  echo MINE >code/site/page; echo THREE >mine/site/page; publish site me; has "your own changes stay" "$($cr8 github run me/site 2>&1)" 'it stays as it is'; same "and run" "$(page 8080)" MINE
  has "a compose file, by its address" "$($cr8 github run "$CR8_GITHUB/team/shop.git" 2>&1)" 'team/shop runs: http://localhost:7501'; same "with the sample settings" "$(page 7501)" SHOP
  same "what the others are" "$($cr8 github repos --format '{{.Name}} {{.With}}' | grep -E 'desk|hello|parts' | sort | tr '\n' ',')" 'me/desk a desktop program (Electron),me/hello a web page,me/parts a Dockerfile in web,'
  has "nothing to build" "$($cr8 github run notes 2>&1)" 'no compose file and no Dockerfile'; has "a desktop program" "$($cr8 github run desk 2>&1)" 'cannot run in a container'
  has "a program in a folder" "$($cr8 github run parts 2>&1)" 'me/parts runs: http://localhost:8081'; same "answers" "$(page 8081)" PART
  has "without a Dockerfile" "$($cr8 github run hello 2>&1)" 'me/hello runs: http://localhost:8082'; same "answers too" "$(page 8082)" HELLO; same "nothing is written into the clone" "$(git -C code/hello status --short)" ""
  same "secrets stay out of a web page" "$($cr8 exec hello-app-1 ls -A /usr/share/nginx/html)" index.html
  has "init shows first" "$($cr8 init --print code/hello)" 'FROM nginx:alpine'; refuse "and asks" $cr8 init code/hello </dev/null; has "init writes" "$($cr8 init --yes code/hello)" 'Wrote Dockerfile, .dockerignore, compose.yaml'; refuse "init never writes over a file" $cr8 init --yes code/hello
  mkdir -p other/shop; echo x >other/shop/f; has "never into a folder with something else" "$($cr8 github run team/shop --to other 2>&1)" 'already something else'; same "which stays" "$(ls -A other/shop)" f
  has "never over another project's containers" "$($cr8 github run team/shop --to third 2>&1)" 'already a project called shop'; same "which run on" "$(page 7501)" SHOP
  $cr8 github logout >/dev/null; same "signing out forgets the token" "$(grep -c token .cr8/github.json)" 0; refuse "and the list" $cr8 github repos; kill $hub; $cr8 rm -f $($cr8 ps -aq) >/dev/null
}

$part; finish
