#!/bin/bash
# Prints the version of the next release. Usage: .github/next-version.sh linux|windows|macos   (needs the git tags)
# It is the version in that folder's Cargo.toml if it is new, otherwise the last release's with 1 added to the last number.
set -euo pipefail
cd "$(dirname "$0")/.."
want=$(sed -n 's/^version = "\(.*\)"/\1/p' "$1/Cargo.toml" | head -1)
last=$(git tag -l "$1-v${want%.*}.*" | sed 's/.*\.//' | sort -n | tail -1)
own=${want##*.}
if [ -n "$last" ] && [ "$last" -ge "$own" ]; then own=$((last + 1)); fi
echo "${want%.*}.$own"
