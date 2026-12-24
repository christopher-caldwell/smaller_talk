# Publish a release

Build and sign on an Apple Silicon Mac, then upload directly to [GitHub Releases](https://github.com/christopher-caldwell/smaller_talk/releases). Pushing a tag alone leaves the current release in place.

## Prepare and test

1. Follow the [local build setup](development.md). Install Minisign and the GitHub CLI, then authenticate with write access to this repository.
2. Set `[workspace.package].version` in `Cargo.toml`. Run `just deps` and `cargo metadata --format-version 1 > /dev/null` to refresh `Cargo.lock`. Include both files in the release PR.
3. Run `just lint`, `just test` and `just dmg` in a clean worktree. Verify the DMG, bundle version and code signature. Launch the copied app’s `Contents/MacOS/Smaller Talk` executable with `SMALLER_TALK_DATA_DIR` set to a temporary directory.
4. After merging, check out the exact merged commit. Reuse the tested files only if the merged tree matches the tested tree. Otherwise rebuild and retest.

For a release that changes the phone UI, [rebuild the embedded assets](mobile-development.md#build-and-serve) before the release build and check that the generated files match the commit. Keep Mobile Access off in a fresh install. Each Mac creates its own HTTPS keys on first enable. Never package a test data folder or use a mobile signing key for release signatures.

## Sign and publish locally

Keep the original Minisign private key outside the repository, readable only by its owner. Back it up securely. Existing installations trust [release.pub](../release.pub), so replacing the key without a transition breaks updates.

Run these commands from the repository root, substituting the actual version and key path. The signing script verifies both signatures locally. The speech signature covers the decompressed executable.

```bash
set -e
version=0.2.1
bash scripts/sign_release.sh "$version" "$HOME/.config/smaller-talk/release.key"
git tag "v$version"
git push origin "refs/tags/v$version"
bash scripts/publish_release.sh "v$version"
```

The publishing script checks the remote tag against the current commit, uploads all four files to a draft, then publishes it as latest. If interrupted, inspect the existing draft and assets before resuming. Never move a published tag.

Download the public DMG, compressed speech helper and both signatures. Verify the DMG and decompressed helper against the tagged public key and check the trusted comments `version:<version>` and `speech:<version>`. Confirm the previous version [finds the update](../README.md#update).

## Manual GitHub Actions fallback

If local publishing is unavailable, push the tested tag and run the [release workflow](../.github/workflows/release.yml) on that tag **instead of publishing locally**. For example, run `gh workflow run release.yml --ref v0.2.1`. The workflow requires a tag containing the manual workflow and the existing `SMALLER_TALK_SIGNING_KEY` Actions secret. It builds on GitHub’s macOS runners and uses the same signing and publishing scripts. Check the workflow result and verify the public downloads as above.
