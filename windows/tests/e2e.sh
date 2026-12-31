#!/bin/bash
# Tests the Windows engine with real containers, for example on GitHub's computers. In Git Bash, as admin (needs rustc):
#   windows/tests/e2e.sh NEW_FOLDER      it installs this version of Cr8 as the service, and takes it away again
set -u
export MSYS_NO_PATHCONV=1
src=$(cd "$(dirname "$0")/.." && pwd); cr8=${CR8_BIN:-$src/target/release/cr8.exe} image=test:1 system=windows port=7100
[ -n "${1:-}" ] && [ ! -e "$1" ] || { echo "name a folder that does not exist yet"; exit 1; }
mkdir -p "$1/bin" && cd "$1" || exit 1
. "$src/../shared/tests/scenarios.sh"
# The small Windows image has no web server.
cat >serve.rs <<'R'
use std::io::{Read, Write};
fn main() {
    for c in std::net::TcpListener::bind("0.0.0.0:80").unwrap().incoming() {
        if let Ok(mut c) = c { let _ = c.read(&mut [0; 4096]); let _ = c.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\npage\n"); }
    }
}
R
rustc -C target-feature=+crt-static -o bin/serve.exe serve.rs || exit 1
serve=(-v "$(here)/bin:C:/bin" $image 'C:\bin\serve.exe')
restart_engine() { powershell -c 'Restart-Service cr8'; }

$cr8 install --data "$(cygpath -w "$PWD/data")" >install.txt 2>&1 || { cat install.txt; exit 1; }
trap '$cr8 rm -f $($cr8 ps -aq) >/dev/null 2>&1; $cr8 uninstall >/dev/null' EXIT
nano=mcr.microsoft.com/windows/nanoserver:${NANO:-ltsc2022}
$cr8 pull -q $nano >/dev/null && $cr8 tag $nano $image || exit 1
has "version" "$($cr8 version)" 'windows containers'
everything; code=$?
# TEMPORARY, to find the cause of "Incorrect function"
echo "RETRIES"; cat /c/Windows/Temp/cr8-retry.txt 2>/dev/null
try() { echo "TRY $1: $($cr8 run --rm "${@:2}" 2>&1 | tail -1)"; }
echo hi >bin/f; mkdir -p other; echo hi >other/f
try "bin" -v "$(here)/bin:C:/bin" $image cmd /c 'type C:\bin\f'
try "other as bin" -v "$(here)/other:C:/bin" $image cmd /c 'type C:\bin\f'
try "bin as d" -v "$(here)/bin:C:/d" $image cmd /c 'type C:\d\f'
try "port" -p 7101:80 $image cmd /c 'echo hi'
try "bin and port" -v "$(here)/bin:C:/bin" -p 7101:80 $image cmd /c 'type C:\bin\f'
code=1

# Images and volumes still work after they were moved to another drive.
to='C:\Cr8-moved'; [[ $PWD != /c/* ]] || to=
if [ "$to" ] && [ ! -e "$to" ]; then
  $cr8 settings storage "$to" >move.txt 2>&1 || cat move.txt; for _ in $(seq 100); do $cr8 version >/dev/null 2>&1 && break; sleep .2; done
  moved="$(run -v 'kept:C:\d' $image cmd /c 'type C:\d\f' 2>>move.txt)"; same "after moving to another drive" "$moved" kept; [ "$(clean <<<"$moved")" = kept ] || { cat move.txt; code=1; }
fi
exit $code
