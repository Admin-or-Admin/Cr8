#!/bin/bash
# Builds the Linux machine for Cr8 on a Mac, into macos/target/release/vm. It needs any docker for ARM,
# also Cr8 itself: DOCKER="macos/target/release/cr8" macos/vm/build.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
docker=${DOCKER:-docker}
to=${1:-macos/target/release/vm}
$docker build -f macos/vm/Dockerfile -t cr8-machine .
id=$($docker create cr8-machine)
trap '$docker rm "$id" >/dev/null' EXIT
mkdir -p "$to"
$docker cp "$id:/out/kernel" "$to/kernel.new"
$docker cp "$id:/out/initrd" "$to/initrd.new"
mv "$to/kernel.new" "$to/kernel"; mv "$to/initrd.new" "$to/initrd"
ls -lh "$to"
