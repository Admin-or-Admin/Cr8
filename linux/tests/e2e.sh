#!/bin/bash
# End-to-end test of the Linux engine, without root: every part runs in throwaway namespaces of its own, all at once.
# Usage: linux/tests/e2e.sh WORK_DIR [PART...]   (needs cargo, curl, python3, iproute2, iptables, a systemd user session)
set -u
work=$(realpath -m "${1:?work dir}"); shift; src=$(realpath "$(dirname "$0")/..")
if [ -z "${CR8_INSIDE:-}" ]; then
  set -e
  mkdir -p "$work/home/engine"; cd "$work"
  get() { # url sha256 file, taken from src/platform.rs so the versions tested are the versions shipped
    [ -f "$3" ] && echo "$2  $3" | sha256sum -c --quiet 2>/dev/null || { curl -sfL -o "$3" "$1"; echo "$2  $3" | sha256sum -c --quiet; }; }
  pick() { grep -oE "\"https://[^\"]*$1[^\"]*\", \"[0-9a-f]{64}\"" "$src/src/platform.rs" | tr -d '",'; }
  get $(pick docker-29) client.tgz & a=$!
  get $(pick compose) home/engine/docker-compose & b=$!
  get https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-minirootfs-3.25.1-x86_64.tar.gz b1382140c8e6c1b83d2aa7a1e2f1ea96d049110e9e75f79ea64af63ec0fa5a53 alpine.tgz & c=$!
  [ -n "${CR8_BIN:-}" ] || (cd "$src" && cargo build --release -q) & d=$!
  wait $a; wait $b; wait $c; wait $d
  [ -f home/engine/docker ] || tar -xzf client.tgz -C home/engine --strip-components=1 docker/docker
  chmod +x home/engine/docker-compose; cp --remove-destination "${CR8_BIN:-$src/target/release/cr8}" home/cr8
  set +e; pids=()
  for part in ${@:-core run net files build}; do
    mkdir -p "$work/$part"
    CR8_INSIDE=$part systemd-run --user --scope -q -p Delegate=yes \
      unshare --user --map-root-user --map-auto --mount --cgroup timeout -k 5 "${LIMIT:-150}" bash "$(realpath "$src/tests/e2e.sh")" "$work" >"$work/$part.log" 2>&1 & pids+=($!)
  done
  failed=0; for p in "${pids[@]}"; do wait $p || failed=1; done
  for part in ${@:-core run net files build}; do sed "s/^/[$part] /" "$work/$part.log"; done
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
  has "mcp docker reports failure" "$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"docker","arguments":{"args":["run","--rm","test:1","sh","-c","echo no; exit 3"]}}}')" '"isError":true'
  echo "RAM service, engine included: $(awk '/VmRSS/{print $2/1024" MB"}' /proc/$daemon/status)"
  $cr8 run --rm -v old:/d test:1 sh -c 'echo keep > /d/f'; check "volume rename" $cr8 volume rename old new
  same "data survives the rename" "$($cr8 run --rm -v new:/d test:1 cat /d/f)" keep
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
  # Everything with cr8's own client, and once with Docker's, which is what options cr8 does not know lead to.
  for how in own docker; do
    [ $how = docker ] && export DOCKER_CUSTOM_HEADERS=x=y || unset DOCKER_CUSTOM_HEADERS
    $cr8 run -d --name t1 -p 7100:80 -l a=b test:1 >out.txt; same "$how: detached" "$(wc -c <out.txt)" 65
    has "$how: ps" "$($cr8 ps)" "^CONTAINER ID +IMAGE +COMMAND +CREATED +STATUS +PORTS +NAMES
$(cut -c1-12 out.txt) +test:1 +\"sh -c 'trap exit.*…\" +.* ago +Up .* +0.0.0.0:7100->80/tcp.* +t1"
    same "$how: ps -q" "$($cr8 ps -q)" "$(cut -c1-12 out.txt)"
    $cr8 exec t1 no-such-program 2>/dev/null; same "$how: exec of nothing" "$?" $([ $how = own ] && echo 127 || echo 1)
    $cr8 run --rm --name t1 test:1 true 2>/dev/null; same "$how: name in use" $? 125
    $cr8 run --rm -v nope test:1 true 2>/dev/null; same "$how: mistake" $? 125
    $cr8 run --rm test:1 /etc/hosts 2>/dev/null; same "$how: not a program" $? 126
    same "$how: both outputs" "$($cr8 run --rm test:1 sh -c 'echo a; echo b >&2; echo c' 2>&1 >/dev/null)" b
    (sleep 1.5; pkill -INT -f 'run --rm --name sig') & $cr8 run --rm --name sig test:1 sh -c 'trap "echo caught; exit 4" INT; while :; do sleep .1; done' >out.txt; same "$how: signals" "$? $(cat out.txt)" "4 caught"
    same "$how: reader goes away" "$($cr8 run --rm test:1 sh -c 'i=0; while [ $i -lt 200 ]; do echo $i; i=$((i+1)); done' | head -1)" 0
    cat >keys.py <<'P'
import pty, os, sys, time, select, fcntl, termios, struct
def talk(args, steps):
    pid, fd = pty.fork()
    if pid == 0: os.execvp(args[0], args)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 33, 77, 0, 0)); out = b""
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
    same "$how: terminal" "$(python3 keys.py $cr8) $($cr8 ps -q -f name=left | wc -l)" "exit 6, exit 7, exit 0 1"
    $cr8 rm -f t1 left >/dev/null
  done
  unset DOCKER_CUSTOM_HEADERS
  $cr8 run -d --name aa --init -e X=1 -h box --label l=1 test:1 sh -c 'echo out; echo err >&2; trap "echo bye; exit 5" TERM; while :; do sleep .1; done' >/dev/null
  same "exec" "$($cr8 exec -e Y=2 -w /etc -u 1000:7 aa sh -c 'echo $X$Y $PWD $(id -u):$(id -g) $(hostname)')" "12 /etc 1000:7 box"
  $cr8 exec aa sh -c 'exit 9'; same "exec exit code" $? 9
  same "exec piped input" "$(echo hi | $cr8 exec -i aa cat)" hi
  has "terminal" "$(script -qec "$cr8 run --rm -it test:1 sh -c 'tty; stty size'" /dev/null </dev/null)" '/dev/pts/0'
  has "top" "$($cr8 top aa)" 'sleep|sh -c'
  has "stats" "$($cr8 stats --no-stream --format '{{.MemUsage}} {{.PIDs}}' aa)" '[1-9].*iB / .* [2-9]'
  check "pause" $cr8 pause aa; refuse "exec while paused" $cr8 exec aa true; check "unpause" $cr8 unpause aa
  $cr8 stop aa >/dev/null; same "stop sends TERM" "$($cr8 logs aa 2>/dev/null | tr '\n' ' ')$($cr8 inspect -f '{{.State.ExitCode}}' aa)" "out bye 5"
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
  has "nor its rights" "$($cr8 run --rm --init test:1 chmod 700 /proc/1/exe 2>&1)" 'Read-only file system'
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
  kill $reg; cd ..; $cr8 rm -f $($cr8 ps -aq) >/dev/null; $cr8 system prune -af --volumes >/dev/null; $cr8 volume rm $($cr8 volume ls -q) >/dev/null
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

$part; finish
