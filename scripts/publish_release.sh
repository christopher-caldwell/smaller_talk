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
elif [[ "$tag" == v0.10.0 ]]; then
  notes="$notes

### What’s new

- Connect an existing [OpenCode 2 setup](https://github.com/$repo/blob/$tag/docs/opencode.md) in Settings → Providers & Models. OpenCode is off by default.
- Browse models grouped by provider. The provider heading stays visible as you scroll.
- Keep an extension panel open when you focus another split. Annotations still go to the chat that opened the panel while it remains visible.
- Review compact annotation pills in the composer and simpler quote lines in sent messages. Extensions can now request a cube icon.
- Open supported HTML visualization references through a file prompt instead of seeing raw metadata.

Model View remains a separately installed extension."
elif [[ "$tag" == v0.10.1 ]]; then
  notes="$notes

### Fixes and improvements

- Resize split chats and embedded panels with fewer redraws when the window falls behind the pointer.
- Make the browser pane narrower and keep annotation outlines with their targets as pages change.
- Navigate the skill picker with the arrow keys and press Enter to insert a skill.
- Keep chats following new replies after restart while preserving your place when you scroll up.
- Clean up browser status lines, visualization references and linked-chat messages in the transcript.
- Let agents [read another chat’s saved messages](https://github.com/$repo/blob/$tag/docs/linked-chats.md) a page at a time. Each page from an unlinked chat requires your approval."
elif [[ "$tag" == v0.10.2 ]]; then
  notes="$notes

This patch reduces lag when dragging the edge of a wide Mac window with split chats and an embedded panel such as Model View."
elif [[ "$tag" == v0.10.3 ]]; then
  notes="$notes

OpenCode now retries a temporary model mismatch during refresh. If another model fails, queued follow-ups can still run on your chosen model. If OpenCode cannot confirm your selection, the message stays queued for retry."
elif [[ "$tag" == v0.11.0 ]]; then
  notes="$notes

### What’s new

- Connect [Gemini through the Antigravity CLI](https://github.com/$repo/blob/$tag/docs/gemini.md) in Settings → Providers & Models. Once connected, select Gemini models from the chat composer.
- Open or preview local files from source citations. Routine provider activity appears as captions in the transcript.
- Run /usage to see provider account usage. Newly completed replies show when they finished."
fi
gh release create "$tag" --repo "$repo" --draft --verify-tag \
  --title "Smaller Talk $version" --generate-notes \
  --notes "$notes" \
  "$image" "$image.minisig" "$speech.gz" "$speech.minisig"
gh release edit "$tag" --repo "$repo" --draft=false --latest
