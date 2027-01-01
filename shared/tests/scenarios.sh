# What must work with real containers on every system. The test of each system (SYSTEM/tests/e2e.sh) starts an engine and reads this file.
# Details belong in unit tests: here is only what shows that all parts work together.
#
# From there: $cr8, $image, $system, $port (a free one), $serve (arguments for `run`: a web server at port 80 that says "page"), and restart_engine.
# The scenarios run at the same time, each in a folder of its own, so they use names of their own.

ok() { echo "PASS $1"; }; bad() { echo "FAIL $1"; }
clean() { tr -d '\r' | sed 's/ *$//'; }
same() { local got; got=$(clean <<<"$2"); [ "$got" = "$3" ] && ok "$1" || bad "$1: got '$got', expected '$3'"; }
has() { grep -qE -- "$3" <<<"$2" && ok "$1" || bad "$1: got '$2'"; }
soon() { local n=$1; shift; for _ in $(seq 100); do "$@" >/dev/null 2>&1 && { ok "$n"; return; }; sleep .2; done; bad "$n"; }
page() { curl -s -m 2 "http://127.0.0.1:$1/"; }
shows() { [ "$(page "$1" | clean)" = "$2" ]; }

if [ "$system" = windows ]; then
  shell=(cmd /c); idle='ping -t 127.0.0.1 >nul'; var='%X%'; show=type; read=(findstr h); tmp='C:\Users\Public\'; in='C:\d\'; admin='-u ContainerAdministrator'
  here() { cygpath -m "$PWD"; }
else
  shell=(sh -c); idle='trap exit TERM; sleep 1000 & wait'; var='$X'; show=cat; read=(cat); tmp=/tmp/; in=/d/; admin=
  here() { pwd -P; }
fi
run() { $cr8 run --rm "$@"; }

running() {
  same "output" "$(run $image "${shell[@]}" 'echo hi')" hi
  run $image "${shell[@]}" 'exit 7'; same "exit code" $? 7
  same "input" "$(echo hello | run -i $image "${read[@]}")" hello
  $cr8 run -d --name life -e X=1 $image "${shell[@]}" "echo started&& $idle" >/dev/null
  same "exec, with the container's variables" "$($cr8 exec life "${shell[@]}" "echo $var")" 1
  has "ps" "$($cr8 ps)" ' life *$'; same "logs" "$($cr8 logs life)" started; has "stats, with its processes" "$($cr8 stats --no-stream life)" 'iB.* [1-9][0-9]* *$'
  has "a shell, without a terminal" "$(echo 'echo hi' | $cr8 shell life 2>&1)" '^hi'
  $cr8 stop -t 1 life >/dev/null; same "stop" "$($cr8 inspect -f '{{.State.Running}}' life)" false
  $cr8 rm life >/dev/null; $cr8 inspect life >/dev/null 2>&1; same "rm" $? 1
}

ports() {
  $cr8 run -d --name web1 -p $port:80 "${serve[@]}" >/dev/null; soon "a published port answers" shows $port page
  has "stats, with its network traffic" "$($cr8 stats --no-stream --format '{{.NetIO}}' web1)" '^[1-9].* / [1-9]'
  has "a port that is taken" "$(run -p $port:80 $image "${shell[@]}" 'exit 0' 2>&1)" 'already'
  $cr8 stop -t 1 web1 >/dev/null; same "and is closed after a stop" "$(page $port)" ""; $cr8 rm web1 >/dev/null
}

files() {
  local at=${in%?}; run $admin -v "kept:$at" $image "${shell[@]}" "echo kept>${in}f"; same "a volume keeps its files" "$(run -v "kept:$at" $image "${shell[@]}" "$show ${in}f")" kept
  mkdir shared; echo mine >shared/f; same "a folder of this computer" "$(run $admin -v "$(here)/shared:$at" $image "${shell[@]}" "$show ${in}f&& echo theirs>${in}g" | clean) $(clean <shared/g)" "mine theirs"
}

building() {
  mkdir app; echo one >app/f; printf 'FROM %s\nCOPY f /f\nRUN echo two >>/f\nCMD cat /f\n' "$image" >app/Dockerfile
  if [ "$system" = windows ]; then has "says that it cannot build yet" "$($cr8 build -t built app 2>&1)" 'cannot build images yet'; return; fi
  $cr8 build -t built app >build.txt 2>&1; same "build" "$? $(run built | tr '\n' ' ')" "0 one two"
  has "the second time from the cache" "$($cr8 build --progress plain -t built app 2>&1)" '[Cc]ache'
}

snapshots() {
  [ "$system" != windows ] || return 0 # not possible there yet
  $cr8 run -d --name data -v data:/d $image sh -c "echo one >/d/f; $idle" >/dev/null; sleep .5
  $cr8 snapshot save data >/dev/null; $cr8 exec data sh -c 'echo two >/d/f'; $cr8 snapshot restore data -y >/dev/null
  same "going back to a snapshot" "$(run -v data:/d $image cat /d/f)" one; $cr8 rm -f data >/dev/null
}

compose() {
  mkdir shop; cd shop || return; echo 'WHO=world' >.env
  cat >compose.yaml <<Y
services:
  db:
    image: $image
    command: ['${shell[0]}', '${shell[1]}', 'echo ok>${tmp}ok&& $idle']
    healthcheck: {test: ['CMD', '${shell[0]}', '${shell[1]}', '$show ${tmp}ok'], interval: 1s}
  web:
    image: $image
    command: ['${shell[0]}', '${shell[1]}', 'echo hello \${WHO}&& $idle']
    depends_on: {db: {condition: service_healthy}}
Y
  local c="$cr8 compose" ping=(ping -c 1); [ "$system" != windows ] || ping=(ping -n 1)
  $c up -d >up.txt 2>&1; same "compose up" $? 0; soon "compose logs" eval "$c logs --no-color | grep -E 'web-1 +\\| hello world'"
  has "services find each other" "$($c exec -T web "${ping[@]}" db)" '[Tt][Tt][Ll]='
  local all db; all=$($c ps -q | sort); db=$($c ps -q db); $c up -d 2>/dev/null; same "nothing changes without a reason" "$($c ps -q | sort)" "$(clean <<<"$all")"
  WHO=you $c up -d 2>/dev/null; [ "$db" = "$($c ps -q db)" ] && [ "$all" != "$($c ps -q | sort)" ] && ok "only what changed is new" || bad "only what changed is new"
  $c down -v -t 1 2>/dev/null; same "compose down" "$($cr8 ps -aq --filter label=com.docker.compose.project=shop)" ""

  printf 'services:\n  job: {image: "%s", command: ["%s", "%s", "exit 4"]}\n  after: {image: "%s", depends_on: {job: {condition: service_completed_successfully}}}\n' "$image" "${shell[@]}" "$image" >fails.yaml
  $c -p fails -f fails.yaml up -d >fails.txt 2>&1; same "a failure stops what depends on it" "$?$($cr8 ps -aq --filter name=fails-after)" 1
  has "and says why" "$(cat fails.txt)" 'after did not start.*code 4'; $c -p fails -f fails.yaml down 2>/dev/null
  if [ "$system" != windows ]; then # nothing can press Ctrl+C there from a script
    $c -p front up >front.txt 2>&1 & local up=$!; soon "compose up in front" grep 'hello world' front.txt; kill -INT $up; wait $up; same "Ctrl+C stops everything" "$?$($cr8 ps -q --filter name=front)" 130; $c -p front down 2>/dev/null
  fi
}

reloading() {
  mkdir -p hot/live; cd hot || return; echo one >live/a; local at=${in%?}
  printf "services:\n  live: {image: '%s', command: ['%s', '%s', '%s'], develop: {watch: [{path: live, action: sync, target: '%s'}]}}\n" "$image" "${shell[@]}" "$idle" "$at" >compose.yaml
  local c="$cr8 compose"; $c watch -d --every 200ms </dev/null >watch.txt 2>&1; same "hot reload starts" $? 0
  echo two >live/b; soon "and copies what changed" eval "$c exec -T live ${shell[*]} '$show ${in}b' | grep two"
  $c watch --stop; $c down -t 1 2>/dev/null
}

# Alone and last, because it stops everything.
restarting() {
  $cr8 run -d --name keep --restart always $image "${shell[@]}" "$idle" >/dev/null; $cr8 run -d --name gone $image "${shell[@]}" "$idle" >/dev/null
  restart_engine; soon "a container comes back with the engine" $cr8 exec keep "${shell[@]}" 'exit 0'
  same "but only if it should" "$($cr8 inspect -f '{{.State.Running}}' gone)" false; $cr8 rm -f keep gone >/dev/null
}

# Runs these at the same time, and shows each when all are done.
together() {
  local s; for s in "$@"; do mkdir -p "$s"; (cd "$s" && t=$SECONDS && $s; echo "TIME $s: $((SECONDS - t)) s") >"$s.log" 2>&1 & done; wait
  for s in "$@"; do grep -q "^TIME $s" "$s.log" || bad "it broke off" >>"$s.log"; sed "s/^/[$s] /" "$s.log"; done
}

everything() {
  { together running ports files building snapshots compose reloading "$@"; together restarting; } | tee result.txt
  local bad; bad=$(grep -c '^\[[a-z_]*\] FAIL' result.txt); echo "$(grep -c '^\[[a-z_]*\] PASS' result.txt) passed, $bad failed"; [ "$bad" = 0 ] || { tail -n 5 */*.txt */*/*.txt 2>/dev/null; false; }
}
