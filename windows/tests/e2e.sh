#!/bin/bash
# Tests the Windows engine and the command line with real containers, for example on GitHub's computers. In Git Bash, as admin:
#   windows/tests/e2e.sh NEW_FOLDER      it installs this version of Cr8 as the service, and takes it away again
set -u
export MSYS_NO_PATHCONV=1
cr8=${CR8_BIN:-$(cd "$(dirname "$0")/.." && pwd)/target/release/cr8.exe}
[ -n "${1:-}" ] && [ ! -e "$1" ] || { echo "name a folder that does not exist yet"; exit 1; }
mkdir -p "$1" && cd "$1" || exit 1
f=0; ok(){ echo "PASS $1"; }; no(){ echo "FAIL $1: $2"; f=$((f+1)); }
clean(){ tr -d '\r' | sed 's/ *$//'; }
same(){ local got; got=$(clean <<<"$2"); [ "$got" = "$3" ] && ok "$1" || no "$1" "got '$got', expected '$3'"; }
has(){ grep -qE -- "$3" <<<"$2" && ok "$1" || no "$1" "got '$2'"; }
$cr8 install --data "$(cygpath -w "$PWD/data")" || exit 1
trap '$cr8 rm -f $($cr8 ps -aq) >/dev/null 2>&1; $cr8 uninstall >/dev/null' EXIT
nano=mcr.microsoft.com/windows/nanoserver:${NANO:-ltsc2022}
$cr8 pull -q $nano >/dev/null; $cr8 tag $nano nano:1; $cr8 images
has "version" "$($cr8 version)" 'windows containers'
same "output" "$($cr8 run --rm nano:1 cmd /c echo hi)" hi
$cr8 run --rm nano:1 cmd /c exit 7; same "exit code" $? 7
same "input" "$(echo hello | $cr8 run --rm -i nano:1 findstr h)" hello
$cr8 run -d --name aa -e X=1 -v data:C:/d nano:1 cmd /c "echo started& ping -t 127.0.0.1 >nul" >/dev/null
same "exec" "$($cr8 exec aa cmd /c 'echo %X%')" 1
$cr8 exec aa cmd /c exit 5; same "exec's exit code" $? 5
$cr8 exec -u ContainerAdministrator aa cmd /c 'echo kept>C:\d\f'; same "a volume" "$($cr8 run --rm -v data:C:/d nano:1 cmd /c 'type C:\d\f')" kept
same "logs" "$($cr8 logs aa)" started; has "ps" "$($cr8 ps)" ' aa *$'; has "inspect" "$($cr8 inspect -f '{{.State.Running}}' aa)" true; has "stats" "$($cr8 stats --no-stream)" 'iB'
$cr8 rm -f aa >/dev/null; same "rm" "$($cr8 ps -aq)" ""
mkdir -p shop/html; cd shop; echo page >html/f; echo 'WHO=world' >.env; echo hidden >key
cat >compose.yaml <<'Y'
services:
  db:
    image: nano:1
    command: ["cmd","/c","echo ok>C:\\Users\\Public\\ok& ping -t 127.0.0.1 >nul"]
    healthcheck: {test: ["CMD","cmd","/c","type C:\\Users\\Public\\ok"], interval: 1s}
    volumes: ["data:C:/data"]
  web:
    image: nano:1
    command: ["cmd","/c","echo hello ${WHO}& ping -t 127.0.0.1 >nul"]
    environment: {WHO: "${WHO}"}
    volumes: ["./html:C:/html:ro"]
    depends_on: {db: {condition: service_healthy}}
    networks: [back]
  tool: {image: "nano:1", profiles: [dev]}
networks: {back: }
volumes: {data: }
Y
c="$cr8 compose"
$c up -d; same "compose up" $? 0; $c ps -a
has "compose logs" "$($c logs --no-color)" 'web-1 +\| hello world'
same "a folder of this computer" "$($c exec -T web cmd /c 'type C:\html\f')" page
has "services find each other" "$($c exec -T web ping -n 1 db)" 'TTL='
b=$($c ps -q); $c up -d 2>/dev/null; same "nothing changes without a reason" "$($c ps -q)" "$(clean <<<"$b")"
web=$($c ps -q web); db=$($c ps -q db); WHO=you $c up -d; [ "$web" != "$($c ps -q web)" ] && [ "$db" = "$($c ps -q db)" ] && ok "only what changed is new" || no "only what changed is new" "$($c ps -a)"
same "compose run" "$($c run --rm -T --no-deps web cmd /c 'echo %WHO%' 2>/dev/null)" world
$c stop -t 1; same "compose stop" "$($c ps -q)" ""; $c start; same "compose start" "$($c ps -q | wc -l | tr -d ' ')" 2
$c down -v; same "compose down" "$($cr8 ps -aq)$($cr8 volume ls -q | grep shop)" ""
printf 'services:\n  job: {image: "nano:1", command: ["cmd","/c","echo working& exit 4"]}\n' >job.yaml
$c -f job.yaml up --exit-code-from job >out.txt 2>&1; same "compose up in front" $? 4; has "shows it" "$(cat out.txt)" 'job-1 +\| working'; $c -f job.yaml down >/dev/null 2>&1
mkdir live; echo one >live/a
cat >hot.yaml <<'Y'
services:
  live: {image: "nano:1", command: ["cmd","/c","ping -t 127.0.0.1 >nul"], develop: {watch: [{path: live, action: sync, target: 'C:\live'}, {path: conf, action: sync+restart, target: 'C:\conf'}]}}
Y
c="$cr8 compose -f hot.yaml"; inside() { $c exec -T live cmd /c "type $1" 2>/dev/null | grep -q "$2"; }; soon() { for _ in $(seq 60); do "$@" && return; sleep .5; done; return 1; }
$c watch -d --every 200ms </dev/null >hot.txt 2>&1; same "hot reload starts" $? 0; cat hot.txt; id=$($c ps -q)
echo two >live/b; soon inside 'C:\live\b' two; same "hot reload copies what changed" $? 0; cat ~/.cr8/watch/*.log; rm live/b; gone() { ! inside 'C:\live\b' two; }; soon gone; same "and deletes" $? 0
mkdir conf; echo three >conf/c; soon inside 'C:\conf\c' three; same "or restarts too" "$? $($c ps -q)" "0 $id"
has "with its timer" "$($c watch --status)" 'every 200 ms'; $c watch --stop; sleep 2; has "until it is stopped" "$($c watch --status)" Off; $c down >/dev/null 2>&1
cd ..; echo "$f failed"; [ $f = 0 ]
