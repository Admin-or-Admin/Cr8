#!/bin/bash
# Tests the engine on a Mac for real, next to yours and without touching it. Build everything first (see CONTRIBUTING.md), then:
#   macos/tests/e2e.sh NEW_FOLDER        it uses the ports 18098 and 18099, and about 1 GB until it is done
set -u
src=$(cd "$(dirname "$0")/.." && pwd); cr8=${CR8_BIN:-$src/target/release/cr8} image=alpine:3.25 system=macos port=18099
[ -n "${1:-}" ] && [ ! -e "$1" ] || { echo "name a folder that does not exist yet"; exit 1; }
mkdir -p "$1/home" && cd "$1" && work=$PWD || exit 1
export CR8_HOME=$work/home CR8_SOCKET=$work/s
trap 'curl -s -X POST --unix-socket "$CR8_SOCKET" http://d/_cr8/quit >/dev/null; for i in $(seq 100); do pgrep -f "$cr8 daemon" >/dev/null || break; [ -e "$CR8_SOCKET" ] || break; sleep .1; done; sleep 2; rm -rf "$work"' EXIT
serve=($image sh -c 'while :; do printf "HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\npage\n" | nc -l -p 80; done')
. "$src/../shared/tests/scenarios.sh"
machines() { pgrep -f Virtualization.VirtualMachine | wc -l | tr -d ' '; }
restart_engine() {
  local before; before=$(machines); $cr8 engine stop; sleep 1; same "the machine stops" "$(machines)" $((before - 1)); $cr8 ps -q >/dev/null # starts it again
}

# ---- only on a Mac ----

shared_folders() {
  mkdir w; echo mac >w/f; $cr8 run -d --name stays -v "$PWD/w:/w" $image sleep 1000 >/dev/null
  run -v "$PWD/w:/w" $image sh -c 'echo linux >/w/g'; same "files belong to you" "$(cat w/g) $(stat -f %u w/g)" "linux $(id -u)"
  echo changed >w/f; same "a change on the Mac shows at once" "$($cr8 exec stays cat /w/f)" changed
  mkdir more; echo more >more/f; same "one more folder, while others are in use" "$(run -v "$PWD/more:/w" $image cat /w/f) $($cr8 exec stays cat /w/f)" "more changed"; $cr8 rm -f stays >/dev/null
  has "a folder that is not shared" "$(run -v /opt/homebrew:/w $image ls 2>&1)" 'not in a folder that containers may use'
}

to_the_mac() {
  mkdir served; echo mac >served/f; (cd served && exec python3 -m http.server 18098 >/dev/null 2>&1) & local py=$!; sleep 1
  same "a container reaches a program on the Mac" "$(run $image wget -qO- http://host.docker.internal:18098/f)" mac; kill $py
}

$cr8 pull -q $image >/dev/null || exit 1
everything shared_folders to_the_mac
