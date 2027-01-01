#!/bin/bash
# Builds the Linux machine for Cr8 on a Mac, into macos/target/release/vm, with a Cr8 for ARM that already works:
# the installed one, or CR8=PROGRAM macos/vm/build.sh
# With SYSTEM=windows, on an Intel or AMD computer: the one for Windows Home, into windows/target/release/vm
# QUICK=1 leaves out what makes the engine small and fast, and takes a quarter of the time.
set -euo pipefail
cd "$(dirname "$0")/../.."
cr8=${CR8:-cr8}
system=${SYSTEM:-macos}
to=${1:-$system/target/release/vm}
root=$([ "$system" = windows ] && echo root.vhd || echo root)
$cr8 build --build-arg SYSTEM="$system" --build-arg QUICK="${QUICK:-}" -f macos/vm/Dockerfile -t cr8-machine .
id=$($cr8 create cr8-machine)
trap '$cr8 rm "$id" >/dev/null' EXIT
mkdir -p "$to"
for f in kernel initrd $root; do $cr8 cp "$id:/out/$f" "$to/$f.new"; done
for f in kernel initrd $root; do mv "$to/$f.new" "$to/$f"; done
ls -lh "$to"
