---
name: smaller-talk-release
description: Cut, publish, resume, or verify a Smaller Talk macOS release. Use when asked to ship a Smaller Talk version, prepare its release PR, or troubleshoot its local Apple Silicon build, Minisign signing, GitHub Releases upload, or updater discovery.
---

# Smaller Talk releases

Build, smoke-test, and sign on the local Apple Silicon Mac. Use GitHub for the PR, tag, and upload of locally signed files. Run the GitHub Actions release workflow only if the maintainer explicitly authorizes that fallback for this release. If the local signing key is unavailable, prepare the local artifacts and ask for the key location or vault access. A merge request alone does not authorize tagging or publishing.

Use the repository root as the working directory. Follow [the release guide](../../../docs/releases.md) for commands and [the build guide](../../../docs/development.md) for prerequisites.

## Start from the actual release state

- Confirm the origin is `christopher-caldwell/smaller_talk`. Check local status, `main`, GitHub access, the latest public release, and any existing local or remote version tag, draft, or release workflow run. Keep existing work and avoid concurrent publishers for the same version.
- For a new version, update the workspace version and lockfile in the release PR. Run `just release-prepare <version>` to perform `just lint`, `just test`, `just dmg` and the isolated smoke test. After merging, confirm the tested and merged Git trees match before reusing the build. If they differ, rerun the gates and rebuild from the exact merged commit.
- Check free space before building. Verify the DMG checksum, Apple Silicon architecture, strict macOS code signature, and bundle version. Copy the app out of the mounted image and smoke-test it with `SMALLER_TALK_DATA_DIR` pointing to a temporary directory. Follow the release guide for embedded phone assets when the phone UI changed.

## Sign and publish

For an authorized release, use `just release <version>` from the clean merged commit, with a numeric version such as `0.9.5`. It performs the signing, publication and verification steps below. Rerun the same recipe to resume. Keep the tested artifacts and release record in `target/`. Use the individual steps below only for troubleshooting or older checkouts.

- Use the original Minisign key trusted by the checkout's `release.pub`. The documented local path is `~/.config/smaller-talk/release.key`. The 1Password Document is named **Smaller Talk release signing key**. If needed, select the maintainer's account and vault. With authorized access, use `op document get` with `--out-file` to write directly into a private temporary directory, suppress stdout, and remove the temporary key even on failure. Never print the key or pass its contents as an argument. If the document cannot be accessed, obtain the location or access from the maintainer.
- Run `bash scripts/sign_release.sh <version> <key-file>` and require both local signatures to verify. Push the tested version tag if it does not already exist. Check an existing tag against the exact release commit. Leave a conflicting tag or public asset in place and report the conflict.
- Use `bash scripts/publish_release.sh <tag>` for a new release. On resume, inspect any existing draft first. Compare its assets with the verified local files, upload only missing assets, and publish once the complete set matches. If the release is already public, proceed to verification.

## Verify the public release

Download the DMG, compressed speech helper, and both detached signatures from the public release. Compare them with the local signed files when available. Verify the DMG and the decompressed speech executable with the tagged `release.pub`. Check the signed comments `version:<version>` and `speech:<version>`. Confirm the previous version's updater finds the new release and GitHub marks it as latest.

Report the tagged commit, release link, checks completed, and any remaining gaps. Keep the signed artifacts and remove disposable launch data and rebuildable files created for the release.
