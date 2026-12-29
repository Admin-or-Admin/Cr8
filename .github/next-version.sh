#!/bin/bash
# Prints the version of the next release, which is the same for all systems. (needs the git tags)
# It is the highest version in the Cargo.toml files if it is new, otherwise the last release's with 1 added to the last number.
set -euo pipefail
cd "$(dirname "$0")/.."
want=$(sed -n '1,/^version/s/^version = "\(.*\)"/\1/p' {linux,windows,macos}/Cargo.toml | sort -V | tail -1)
# The first releases were separate for each system, with tags like linux-v0.1.3.
last=$(git tag -l "v${want%.*}.*" "*-v${want%.*}.*" | sed 's/.*\.//' | sort -n | tail -1)
own=${want##*.}
if [ -n "$last" ] && [ "$last" -ge "$own" ]; then own=$((last + 1)); fi
echo "${want%.*}.$own"
