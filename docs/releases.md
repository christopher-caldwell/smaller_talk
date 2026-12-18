# Publish a release

The [release workflow](../.github/workflows/release.yml) runs when you push a version tag such as `v0.1.2`. Merging to `main` alone leaves the current release in place.

1. Follow the [local build setup](development.md). Set `[workspace.package].version` in `Cargo.toml` to the new `MAJOR.MINOR.PATCH` version. Run `just deps` and `cargo metadata --format-version 1 > /dev/null` to refresh `Cargo.lock`. Commit both files.
2. Run `just dmg` and test `target/Smaller-Talk-<version>-macos-arm64.dmg`. To isolate the test, launch the copied app’s `Contents/MacOS/Smaller Talk` executable with `SMALLER_TALK_DATA_DIR` set to an empty temporary directory.
3. Once the changes land on `main`, check out the exact release commit. For version 0.1.2, run `git tag v0.1.2` followed by `git push origin refs/tags/v0.1.2`.
4. Check the [workflow run](https://github.com/christopher-caldwell/smaller_talk/actions/workflows/release.yml). Confirm the [published release](https://github.com/christopher-caldwell/smaller_talk/releases) includes the DMG, compressed speech helper, and two Minisign signatures. Verify that an older installation [finds the update](../README.md#update).

## Signing

GitHub Actions builds both components on macOS ARM64, signs them, and verifies them against [release.pub](../release.pub) before publishing. The speech signature covers the decompressed executable.

The GitHub Actions secret `SMALLER_TALK_SIGNING_KEY` holds the complete unencrypted Minisign private key file. Keep a secure backup outside the repository. Changing this key without a transition breaks updates for existing installations.

To check signing locally, install Minisign and run `bash scripts/sign_release.sh <version> <private-key-path>` after building the DMG.
