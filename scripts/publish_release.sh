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
notes="Download the DMG for Apple Silicon. Read Aloud is optional and installed from Settings. This build is ad-hoc signed and not notarized. [Installation and upgrades](https://github.com/$repo/blob/$tag/README.md#install-on-mac)."
if [[ "$tag" == v0.9.5 ]]; then
  notes="$notes

Model View annotations can now be edited in drafts and reviewed from numbered transcript links. Copy, cut, paste and select all follow focus in embedded web views.

[Model View](https://github.com/christopher-caldwell/model-view/blob/8c1dcbd875afca0aa855c2cb84684a1eb2a05ad5/smaller-talk/README.md) is a separate extension. Use the chat-bound registration. Older Preview notes with random IDs can be reviewed. Reattach them to edit them."
fi
gh release create "$tag" --repo "$repo" --draft --verify-tag \
  --title "Smaller Talk $version" --generate-notes \
  --notes "$notes" \
  "$image" "$image.minisig" "$speech.gz" "$speech.minisig"
gh release edit "$tag" --repo "$repo" --draft=false --latest
