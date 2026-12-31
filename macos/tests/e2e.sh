#!/bin/bash
# Tests the engine on a Mac for real, next to yours and without touching it. Build everything first (see CONTRIBUTING.md), then:
#   macos/tests/e2e.sh NEW_FOLDER        it uses the ports 18096 to 18099, and about 1 GB until it is done
set -u
cr8=${CR8_BIN:-$(cd "$(dirname "$0")/.." && pwd)/target/release/cr8}
[ -n "${1:-}" ] && [ ! -e "$1" ] || { echo "name a folder that does not exist yet"; exit 1; }
mkdir -p "$1/home" && cd "$1" && work=$PWD || exit 1
export CR8_HOME=$work/home CR8_SOCKET=$work/s
trap 'curl -s -X POST --unix-socket "$CR8_SOCKET" http://d/_cr8/quit >/dev/null; for i in $(seq 100); do pgrep -f "$cr8 daemon" >/dev/null || break; [ -e "$CR8_SOCKET" ] || break; sleep .1; done; sleep 2; rm -rf "$work"' EXIT
machines(){ pgrep -f Virtualization.VirtualMachine | wc -l | tr -d ' '; }
f=0; ok(){ echo "PASS $1"; }; no(){ echo "FAIL $1: $2"; f=$((f+1)); }
same(){ [ "$2" = "$3" ] && ok "$1" || no "$1" "got '$2', expected '$3'"; }
has(){ grep -qE -- "$3" <<<"$2" && ok "$1" || no "$1" "got '$2'"; }
code(){ curl -s -m 10 -o /dev/null -w '%{http_code}' "$1"; }
$cr8 rm -f web udp keep hold >/dev/null 2>&1; $cr8 volume rm va vb vc >/dev/null 2>&1
$cr8 pull -q nginx:alpine >/dev/null; $cr8 pull -q alpine:3.25 >/dev/null; A="$cr8 run --rm alpine:3.25"
same "exit code" "$($A sh -c 'exit 7'; echo $?)" 7
same "300 KB through stdin" "$(head -c 300000 /dev/zero | $cr8 run --rm -i alpine:3.25 wc -c)" 300000
$cr8 run -d --name web -p 18099:80 nginx:alpine >/dev/null
for i in $(seq 30); do [ "$(code http://127.0.0.1:18099)" = 200 ] && break; sleep .1; done # nginx itself needs a moment
same "published port" "$(code http://127.0.0.1:18099)" 200
same "port over IPv6" "$(code 'http://[::1]:18099')" 200
same "200 requests, 20 at once" "$(seq 200 | xargs -P20 -I{} curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:18099 | sort | uniq -c | tr -s ' ')" " 200 200"
has "port already published" "$($cr8 run --rm -p 18099:80 nginx:alpine true 2>&1)" 'already|in use|used'
python3 -m http.server 18098 >/dev/null 2>&1 & py=$!; sleep 1
has "port of another Mac program" "$($cr8 run --rm -p 18098:80 nginx:alpine true 2>&1)" '18098 is used by .*[Pp]ython'
same "container reaches a Mac program" "$($A sh -c 'wget -qO- http://host.docker.internal:18098 >/dev/null && echo yes')" yes; kill $py
has "doctor names the container" "$($cr8 doctor 18099 2>&1)" 'web'
$cr8 network create moves >/dev/null; $cr8 run -d --name moved --network moves -p 18096:80 nginx:alpine >/dev/null; $cr8 network move -f moves 10.77.0.0/24; for i in $(seq 30); do [ "$(code http://127.0.0.1:18096)" = 200 ] && break; sleep .1; done
same "a network with other addresses, and the port opens again" "$(code http://127.0.0.1:18096) $($cr8 exec moved hostname -i)" "200 10.77.0.2"; $cr8 rm -f moved >/dev/null; $cr8 network rm moves >/dev/null
$cr8 names on --port 18097 >/dev/null; same "by name, in the machine's network" "$(code http://web.localhost:18097) $(code http://nope.localhost:18097)" "200 404"; $cr8 names off >/dev/null
$cr8 stop -t 1 web >/dev/null; same "port closes after stop" "$(code http://127.0.0.1:18099)" 000
$cr8 start web >/dev/null; same "port opens again" "$(code http://127.0.0.1:18099)" 200
$cr8 run -d --name udp -p 18097:9/udp alpine:3.25 sh -c 'nc -u -l -p 9 -e cat' >/dev/null; sleep .5
same "udp" "$(python3 -c "
import socket;s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM);s.settimeout(3);s.sendto(b'ping',('127.0.0.1',18097));print(s.recv(99).decode())" 2>&1 | tail -1)" ping
mkdir -p w; echo mac > w/f; same "reads a Mac file" "$($cr8 run --rm -v $work/w:/w alpine:3.25 cat /w/f)" mac
$cr8 run --rm -v $work/w:/w alpine:3.25 sh -c 'echo linux > /w/g'; same "writes a Mac file, owned by you" "$(cat w/g) $(stat -f %u w/g)" "linux $(id -u)"
mkdir -p /tmp/cr8-test; echo t > /tmp/cr8-test/f; same "/tmp works" "$($cr8 run --rm -v /tmp/cr8-test:/w alpine:3.25 cat /w/f)" t; rm -r /tmp/cr8-test
$cr8 run -d --name stays -v $work/w:/w alpine:3.25 sleep 1000 >/dev/null
same "20 more folders, one after the other" "$(for i in $(seq 20); do mkdir -p "m/a $i"; echo $i >"m/a $i/f"; $cr8 run --rm -v "$work/m/a $i:/w" alpine:3.25 cat /w/f; done | tr '\n' ' ')" "$(seq 20 | tr '\n' ' ')"
same "a running container keeps its folder meanwhile" "$($cr8 exec stays cat /w/f)" mac
mv w w-old; mkdir w; echo new > w/f; same "a folder that was deleted and made again" "$($cr8 run --rm -v $work/w:/w alpine:3.25 cat /w/f)" new; $cr8 rm -f stays >/dev/null
same "a file, and a folder that is missing" "$($cr8 run --rm -v $work/w/f:/x -v $work/w/made/here:/y alpine:3.25 sh -c 'cat /x; touch /y/z') $(ls w/made/here)" "new z"
same "only folders in use are shared" "$(python3 -c "import json;print([f for f in json.load(open('home/config.json'))['shared'] if not f.startswith(('$(realpath "$work")/','/private/tmp/cr8-test'))])")" "[]"
same "process limit" "$($A cat /sys/fs/cgroup/pids.max) $($cr8 run --rm --pids-limit 50 alpine:3.25 cat /sys/fs/cgroup/pids.max) $($cr8 run --rm --pids-limit -1 alpine:3.25 cat /sys/fs/cgroup/pids.max)" "8192 50 max"
d='for how in "<" ">"; do (eval ": $how/dev/x") 2>/dev/null && echo yes || echo no; done' x=/dev/loop-control
same "devices follow their permissions" "$(for p in r w rwm; do $cr8 run --rm --device $x:/dev/x:$p alpine:3.25 sh -c "$d"; done | tr '\n' ' ')" "yes no no yes yes yes "
same "a device nobody gave" "$($cr8 run --rm --cap-add MKNOD alpine:3.25 sh -c "mknod /dev/x c 10 237; $d" | tr '\n' ' ')" "no no "
has "a bad device permission" "$($cr8 run --rm --device $x:/dev/x:q alpine:3.25 true 2>&1)" 'not a device permission'
has "nothing is mounted over /proc" "$($cr8 run --rm -v $work/w:/proc/sys alpine:3.25 true 2>&1)" 'part of /proc or /sys'
has "/proc and /sys stay read-only" "$($cr8 run --rm -v $work/w:/w alpine:3.25 sh -c 'grep -cE " /(proc/sys|sys) ro," /proc/self/mountinfo; echo 1 >/proc/sys/vm/swappiness' 2>&1 | tr '\n' ' ')" '^2 .*[Rr]ead-only'
same "a setting for the network still works" "$($cr8 run --rm --sysctl net.ipv4.ip_forward=0 alpine:3.25 cat /proc/sys/net/ipv4/ip_forward)" 0
has "no line from a container to the Mac" "$($A sh -c 'apk add -q socat; socat -u OPEN:/dev/null VSOCK-CONNECT:2:1' 2>&1)" 'not supported'
has "folder that is not shared" "$($cr8 run --rm -v /opt/homebrew:/w alpine:3.25 ls 2>&1)" 'not in a folder that containers may use'
same "the engine's socket in a container" "$($cr8 run --rm -v /var/run/docker.sock:/var/run/docker.sock alpine:3.25 sh -c 'apk add -q curl && curl -s --unix-socket /var/run/docker.sock http://d/_ping')" OK
$cr8 run -d --name snap -p 18096:80 -v snapped:/usr/share/nginx/html nginx:alpine >/dev/null; $cr8 exec snap sh -c 'echo one >/usr/share/nginx/html/index.html'; $cr8 snapshot save snap >/dev/null
$cr8 exec snap sh -c 'echo two >/usr/share/nginx/html/index.html'; $cr8 snapshot restore snap -y >/dev/null; for i in $(seq 30); do [ "$(code http://127.0.0.1:18096)" = 200 ] && break; sleep .1; done
same "going back to a snapshot, and the port opens again" "$(curl -s http://127.0.0.1:18096)" one; $cr8 rm -f snap >/dev/null; $cr8 volume rm snapped >/dev/null; $cr8 snapshot rm snapped $($cr8 snapshot ls snapped -q) >/dev/null
mkdir -p b; printf 'FROM alpine:3.25 AS a\nRUN --mount=type=secret,id=k cat /run/secrets/k > /k\nFROM alpine:3.25\nCOPY --from=a /k /k\nCOPY f /f\nRUN apk add -q jq\nCMD cat /k /f\n' > b/Dockerfile; echo file > b/f; echo secret > key
has "build with stages and a secret" "$($cr8 build -t cr8-test --secret id=k,src=key b 2>&1 | tail -3)" 'Successfully tagged'
same "built image" "$($cr8 run --rm cr8-test | tr '\n' ' ')" "secret file "
mkdir -p c; cat > c/compose.yaml <<Y
name: cr8-test
services:
  db: {image: "alpine:3.25", init: true, command: [sh, -c, "sleep 1; touch /ok; exec sleep 1000"], healthcheck: {test: [CMD, test, -f, /ok]}}
  web: {image: "nginx:alpine", ports: ["18096:80"], volumes: ["./html:/usr/share/nginx/html"], depends_on: {db: {condition: service_healthy}}}
Y
mkdir -p c/html; echo hello > c/html/index.html
s=$(python3 -c 'import time;print(time.time())'); $cr8 compose -f c/compose.yaml up -d >c.txt 2>&1 || cat c.txt; echo "TIME compose with a 1 s start: $(python3 -c "import time;print(round(time.time()-$s,2))") s"
same "compose serves a Mac folder" "$(curl -s http://127.0.0.1:18096)" hello
echo changed > c/html/index.html; same "a change on the Mac shows at once" "$(curl -s http://127.0.0.1:18096)" changed
same "names in compose" "$($cr8 exec cr8-test-web-1 getent hosts db | wc -l | tr -d ' ')" 1
$cr8 compose -f c/compose.yaml down -t 1 >/dev/null 2>&1; same "compose down" "$($cr8 ps -aq --filter label=com.docker.compose.project=cr8-test)" ""
$cr8 run --rm -v va:/d alpine:3.25 sh -c 'echo keep > /d/f; chown 999 /d'
$cr8 volume rename va vb && same "volume rename" "$($cr8 run --rm -v vb:/d alpine:3.25 cat /d/f)" keep
rm -f v.gz; $cr8 volume export vb v.gz && $cr8 volume import vc v.gz && same "volume export and import" "$($cr8 run --rm -v vc:/d alpine:3.25 sh -c 'cat /d/f; stat -c %u /d' | tr '\n' ' ')" "keep 999 "
files() { curl -s -m 10 --unix-socket $CR8_SOCKET "http://d/_cr8/volumes/$1?name=vb&path=${2:-}"; }
$cr8 run --rm -v vb:/d alpine:3.25 sh -c 'mkdir "/d/a b"; echo deep >"/d/a b/g"; ln -s /etc /d/out; mkfifo /d/pipe'; has "files in a volume" "$(files files)" '"Kind":"folder".*"Name":"a b"'
same "a file in it, or its start" "$(files file a%20b/g) $(files file 'f&limit=2')" "deep ke"
has "no way out of a volume" "$(files files out)$(files file out/passwd)$(files file ../volume.json)$(files file pipe)" '^(\{"message":[^}]*\}){4}$'
$cr8 run -d --name keep --restart always alpine:3.25 sleep 9999 >/dev/null
has "window data" "$(curl -s --unix-socket $CR8_SOCKET http://d/_cr8/status)" '"Attached":false,.*"EngineRunning":true'
before=$(machines); $cr8 engine stop; same "stops" "$($cr8 engine status | cut -c1-7)" stopped; sleep 1; same "the machine is gone" "$(machines)" $((before-1))
s=$(python3 -c 'import time;print(time.time())'); $cr8 ps -q >/dev/null; echo "TIME start of the engine: $(python3 -c "import time;print(round(time.time()-$s,2))") s"; sleep 1
has "restart policy after a stop" "$($cr8 ps --format '{{.Names}}')" keep
echo "$f failed"; [ $f = 0 ]
