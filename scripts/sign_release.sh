#!/bin/bash
# Sign the DMG and the exact helper bytes the app verifies before each launch.
set -euo pipefail
version=${1:?expected a release version}
key=${2:?expected a Minisign secret key path}
image="target/Smaller-Talk-$version-macos-arm64.dmg"
helper="target/release/smaller-talk-speech-helper"
speech="target/Smaller-Talk-Speech-$version-macos-arm64"
test -f "$image" || { echo "Release tag must match the Cargo workspace version" >&2; exit 1; }
lipo "$helper" -verify_arch arm64
codesign --verify --strict "$helper"
gzip -cn "$helper" > "$speech.gz"
minisign -S -W -s "$key" -m "$helper" -t "speech:$version" -x "$speech.minisig"
minisign -S -W -s "$key" -m "$image" -t "version:$version" -x "$image.minisig"
minisign -V -P "$(cat release.pub)" -m "$helper" -x "$speech.minisig"
minisign -V -P "$(cat release.pub)" -m "$image" -x "$image.minisig"
