#!/bin/bash
# Run from the tested commit after signing and pushing its version tag.
set -euo pipefail
tag=${1:?expected a vMAJOR.MINOR.PATCH tag}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Invalid release tag: $tag" >&2; exit 1; }
repo=christopher-caldwell/smaller_talk
commit=$(gh api "repos/$repo/commits/tags/$tag" --jq .sha)
[[ $commit == "$(git rev-parse HEAD)" ]] || { echo "Remote tag $tag must match HEAD" >&2; exit 1; }

version=${tag#v}
image="target/Smaller-Talk-$version-macos-arm64.dmg"
speech="target/Smaller-Talk-Speech-$version-macos-arm64"
gh release create "$tag" --repo "$repo" --draft --verify-tag \
  --title "Smaller Talk $version" --generate-notes \
  --notes "Download the DMG for Apple Silicon. Read Aloud is optional and installed from Settings. This build is ad-hoc signed and not notarized. [Installation and upgrades](https://github.com/$repo/blob/$tag/README.md#install-on-mac)." \
  "$image" "$image.minisig" "$speech.gz" "$speech.minisig"
gh release edit "$tag" --repo "$repo" --draft=false --latest
