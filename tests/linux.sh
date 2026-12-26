#!/bin/bash
# End-to-end test against a real engine, without root: everything runs in throwaway namespaces.
# Usage: tests/linux.sh WORK_DIR   (needs cargo, curl, systemd user session)
set -u
work=$(realpath -m "${1:?work dir}"); src=$(realpath "$(dirname "$0")/..")
if [ -z "${BD_INSIDE:-}" ]; then
  set -e
  mkdir -p "$work/home/engine"; cd "$work"
  get() { # url sha256 file, taken from src/linux.rs so the versions tested are the versions shipped
    [ -f "$3" ] && echo "$2  $3" | sha256sum -c --quiet 2>/dev/null || { curl -sfL -o "$3" "$1"; echo "$2  $3" | sha256sum -c --quiet; }; }
  pick() { grep -oE "\"https://[^\"]*$1[^\"]*\", \"[0-9a-f]{64}\"" "$src/src/linux.rs" | tr -d '",'; }
  get $(pick docker-29) engine.tgz & a=$!
  get $(pick compose) home/engine/docker-compose & b=$!
  get https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/x86_64/alpine-minirootfs-3.25.1-x86_64.tar.gz b1382140c8e6c1b83d2aa7a1e2f1ea96d049110e9e75f79ea64af63ec0fa5a53 alpine.tgz & c=$!
  (cd "$src" && cargo test --release -q 2>&1 | tail -4 && cargo build --release -q) & d=$!
  wait $a; wait $b; wait $c; wait $d
  tar -xzf engine.tgz -C home/engine --strip-components=1; chmod +x home/engine/docker-compose; cp "$src/target/release/bd" home/bd
  BD_INSIDE=1 exec systemd-run --user --scope -q -p Delegate=yes \
    unshare --user --map-root-user --map-auto --net --mount --cgroup --pid --fork --mount-proc --kill-child bash "$(realpath "$src/tests/linux.sh")" "$work"
fi

mount -t tmpfs none /run; mount -t cgroup2 none /sys/fs/cgroup; ip link set lo up
mkdir -p /sys/fs/cgroup/init; for p in $(cat /sys/fs/cgroup/cgroup.procs); do echo "$p" >/sys/fs/cgroup/init/cgroup.procs; done 2>/dev/null
for ctl in $(cat /sys/fs/cgroup/cgroup.controllers); do echo "+$ctl" >/sys/fs/cgroup/cgroup.subtree_control; done 2>/dev/null
cd "$work"; export BD_HOME=$work/home BD_SOCKET=/run/bd.sock BD_ENGINE_SOCKET=/run/bd/engine.sock SUDO_UID=0
bd=$BD_HOME/bd; direct() { DOCKER_HOST=unix://$BD_ENGINE_SOCKET "$@"; }
fails=0; ok() { echo "PASS $1"; }; bad() { echo "FAIL $1"; fails=$((fails+1)); }
check() { local n=$1; shift; if "$@" >out.txt 2>&1; then ok "$n"; else bad "$n"; tail -5 out.txt; fi; }
now() { date +%s%N; }; since() { echo "$((($(now)-$1)/1000000)) ms"; }
stopall() { [ -n "${daemon:-}" ] && kill "$daemon" 2>/dev/null && wait "$daemon"; cp "$work/data/engine.log" "$work/engine.log"; umount -l "$work/data" 2>/dev/null; rm -rf "$work/data" "$work"/*.gz.out; }
trap stopall EXIT

$bd daemon --data "$work/data" --idle 1 2>daemon.log & daemon=$!
for i in $(seq 100); do [ -S $BD_SOCKET ] && break; sleep .05; done
if ! $bd version >v.txt 2>&1; then cat v.txt daemon.log; tail -20 "$work/data/engine.log"; exit 1; fi
ok "engine answers"; $bd import alpine.tgz test:1 >/dev/null

$bd engine stop; t=$(now); $bd ps >/dev/null && echo "TIME engine asleep to 'bd ps' answered: $(since $t)"
run5() { local t=$(now); for i in 1 2 3 4 5; do "$@" run --rm --network none test:1 true; done; echo "$((($(now)-t)/5000000)) ms"; }
echo "TIME container run, direct: $(run5 direct "$BD_HOME/engine/docker")"; echo "TIME container run, bd:     $(run5 $bd)"

n=$(head -c 300000 /dev/zero | $bd run --rm -i --network none test:1 wc -c); [ "$n" = 300000 ] && ok "piped input" || bad "piped input: $n"
$bd run --rm --network none test:1 sh -c 'exit 7'; [ $? = 7 ] && ok "exit code" || bad "exit code"

mkdir -p app; cat >app/compose.yaml <<'Y'
services:
  db:
    image: test:1
    network_mode: none
    init: true
    command: ["sh","-c","echo loading; sleep 3; touch /ready; echo ready; exec sleep 1000"]
    healthcheck: {test: ["CMD","test","-f","/ready"]}
  web:
    image: test:1
    network_mode: none
    init: true
    command: ["sleep","1000"]
    depends_on: {db: {condition: service_healthy}}
Y
cd app
t=$(now); direct "$BD_HOME/engine/docker-compose" up -d 2>/dev/null; echo "TIME compose up, plain Docker: $(since $t)"; $bd why app-db-1 >../why-plain.txt 2>&1
direct "$BD_HOME/engine/docker-compose" down -t 1 2>/dev/null
t=$(now); $bd compose up -d 2>/dev/null; echo "TIME compose up, bd:           $(since $t)"
$bd why app-db-1 >../why-bd.txt; cd ..
grep -q 'waits 30 s before' why-plain.txt && ok "why explains the slow start" || { bad "why (plain)"; cat why-plain.txt; }
grep -q 'after:  loading' why-bd.txt && ! grep -q 'waits 30 s' why-bd.txt && ok "why finds the slow step" || { bad "why (bd)"; cat why-bd.txt; }

mcp() { printf '%s\n' "$1" | $bd mcp; }
r=$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"overview","arguments":{}}}'); grep -q 'app-db-1.*healthy.*ready in' <<<"$r" && ok "mcp overview" || bad "mcp overview: $r"
r=$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"start_and_wait","arguments":{"container":"app-db-1","restart":true}}}'); grep -q 'Healthy after' <<<"$r" && ok "mcp start_and_wait: $(grep -o 'Healthy after [0-9.]* s' <<<"$r")" || bad "mcp start_and_wait: $r"
r=$(mcp '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"docker","arguments":{"args":["run","--rm","--network","none","test:1","sh","-c","echo no; exit 3"]}}}'); grep -q '"isError":true' <<<"$r" && ok "mcp docker reports failure" || bad "mcp docker: $r"

BD_NO_BROWSER=1 $bd ui >ui.url & ui=$!; for i in $(seq 40); do [ -s ui.url ] && break; sleep .05; done; url=$(cat ui.url); base=${url%%/\?*}
code() { curl -s -o body.txt -w '%{http_code}' "$@"; }
[ "$(code "$base/docker/containers/json")" = 403 ] && ok "window refuses strangers" || bad "window open to strangers"
curl -s -c jar "$url" -o /dev/null; [ "$(code -b jar "$base/")$(code -b jar "$base/docker/containers/json")$(code -b jar "$base/bd/junk")" = 200200200 ] && ok "window serves its page and data" || bad "window: $(cat body.txt)"
echo "RAM service: $(awk '/VmRSS/{print $2/1024" MB"}' /proc/$daemon/status), window: $(awk '/VmRSS/{print $2/1024" MB"}' /proc/$ui/status), engine: $(ps -C dockerd,containerd -o rss= | awk '{s+=$1}END{print s/1024" MB"}')"
kill $ui

$bd run --rm --network none -v old:/d test:1 sh -c 'echo keep > /d/f' ; check "volume rename" $bd volume rename old new
[ "$($bd run --rm --network none -v new:/d test:1 cat /d/f)" = keep ] && ok "data survives the rename" || bad "data after rename"
check "volume export" $bd volume export new v.gz.out; check "volume import" $bd volume import copy v.gz.out
[ "$($bd run --rm --network none -v copy:/d test:1 cat /d/f)" = keep ] && ok "data survives export and import" || bad "data after import"
$bd volume export new v.gz.out 2>/dev/null && bad "export overwrote a file" || ok "export never overwrites"
echo garbage >bad.gz.out; $bd volume import junk bad.gz.out 2>/dev/null; $bd volume inspect junk >/dev/null 2>&1 && bad "failed import left a volume" || ok "failed import cleans up"
$bd volume rename new copy 2>/dev/null && bad "rename overwrote a volume" || ok "rename never overwrites"

(cd app && $bd compose stop -t 1 2>/dev/null)
echo n | $bd clean >clean.txt; grep -q 'Nothing was deleted' clean.txt && [ "$($bd ps -aq | wc -l)" = 2 ] && ok "clean asks first" || bad "clean asks first"
$bd clean --yes >/dev/null; [ "$($bd ps -aq | wc -l)" = 0 ] && [ "$($bd volume ls -q | wc -l)" = 2 ] && ok "clean keeps volumes" || bad "clean"

for i in $(seq 110); do $bd engine status | grep -q asleep && break; sleep 1; done
$bd engine status | grep -q asleep && ok "engine sleeps when idle" || bad "engine never slept"
[ -z "$(pgrep -x dockerd)" ] && ok "asleep means no engine process" || bad "dockerd still there"
echo "$fails failed"; exit $fails
