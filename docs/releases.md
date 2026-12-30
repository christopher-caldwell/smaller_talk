# Publish a release

Build and sign on an Apple Silicon Mac, then upload directly to [GitHub Releases](https://github.com/christopher-caldwell/smaller_talk/releases). Pushing a tag alone leaves the current release in place.

## Prepare the release PR

1. Follow the [local build setup](development.md). Install Python 3.11 or newer, Minisign and the GitHub CLI. Authenticate with write access to this repository. For signing, put `op-handoff` on the release agent’s `PATH`. Follow `op-handoff guide setup macos` to import the `smaller-talk` alias from the release Mac’s private lookup and enroll the existing signing service account in Keychain.
2. Set `[workspace.package].version` in `Cargo.toml`. Run `just deps` and `cargo metadata --format-version 1 > /dev/null` to refresh `Cargo.lock`. Commit both in the release PR.
3. In a clean worktree, run `just release-prepare 0.9.5`, substituting the intended version. This runs lint, tests and packaging locally, checks the DMG, arm64 app, signature and version, and launches a copy with a temporary database. It runs the [offline memory benchmark](memory-benchmark.md#run-the-release-memory-check) on that copy and records the report location, Git tree and file hashes in `target/` without reading the signing key or publishing.
4. Merge the reviewed PR and check out the exact merged commit in the same worktree. Keep the default Cargo target directory.

For a release that changes the phone UI, [rebuild the embedded assets](mobile-development.md#build-and-serve) before the release build and check that the generated files match the commit. Keep Mobile Access off in a fresh install. Each Mac creates its own HTTPS keys on first enable. Never package a test data folder or use a mobile signing key for release signatures.

## Hand off a prepared build

For preparation only, stop after `just release-prepare <version>`. Record the worktree path, commit, version, DMG and report location. Keep these files together in that worktree until publication finishes.

- `target/release-<version>.json` records the Git tree and hashes of the DMG, speech helper and benchmark summary.
- `target/Smaller-Talk-<version>-macos-arm64.dmg` and `target/release/smaller-talk-speech-helper` are the tested release inputs.
- The record’s `benchmark.suite` points to `suite.json`. Open `report.md` beside it to review all eight launches and compare app footprint in MiB. Report any failed scenarios separately from memory changes.

A standalone benchmark on another build cannot qualify the DMG. If a candidate predates the benchmark controls, prepare a new build from the branch containing the controls. Merge that branch before publishing and check out the merged commit in the prepared worktree. A merge that preserves the Git tree allows the recipe to reuse the measured files. Avoid older signing shortcuts that bypass the checks.

## Sign and publish locally

Keep the original Minisign private key outside the repository, readable only by its owner. Back it up securely. Existing installations trust [release.pub](../release.pub), so replacing the key without a transition breaks updates.

Run the following from the clean, merged checkout. This command publishes immediately after signing.

```sh
just release 0.9.5
```

Use the version from the merged PR, without a `v` prefix. The recipe checks upstream main and existing tags and releases. It repeats preparation if the tested tree or build hashes have changed. Allow 40 GB free for a fresh build. The recipe retrieves the existing signing Document through `op-handoff with-file smaller-talk`. The Keychain-backed service account works without a 1Password desktop approval. The key is available to the signer for that run and the temporary file is removed afterward.

The recipe verifies both signatures, pushes the version tag, publishes all four files and checks the downloaded files, signed versions, latest release and updater discovery from the previous stable version. It never dispatches an Actions workflow.

Keep the desktop visible during the benchmark. Review idle, sampled peaks and post-history footprint in the terminal or `.dev/memory-bench/release-<version>-<timestamp>/report.md`. By default, the complete offline suite must pass before signing. It runs three playback launches and one launch each for scrolling, navigation, split and WebKit resizing, browser annotations and commands. Filtered development runs cannot substitute for this check. No numeric memory limit is enforced. A matching preparation record lets publication reuse the measured build.

When explicitly authorized to omit the offline suite, use `just release <version> --skip-benchmark`. The receipt records the skip. Resuming that build requires the same flag. Lint, tests, packaging, smoke checks and signature verification still run.

If interrupted, rerun the same command. Keep the original files in `target/` and the benchmark directory until verification finishes. Matching signed files are reused. Existing draft uploads are compared before missing files are added. A public release is only verified. If a tag or asset conflicts, investigate before proceeding. Never move a published tag.

Run `python3 -m unittest discover -s scripts -p 'test_release.py'` to exercise the release flow offline.

## Manual GitHub Actions fallback

The manual workflow runs the same offline benchmark on the release executable before signing. It shows the measurements in the build summary and retains the Markdown report and compact JSON as a separate artifact for 30 days. Compare runs on similar hardware.

If local publishing is unavailable, push the tested tag and run the [release workflow](../.github/workflows/release.yml) on that tag **instead of publishing locally**. For example, run `gh workflow run release.yml --ref v0.2.1`. The workflow requires a tag containing the manual workflow and the existing `SMALLER_TALK_SIGNING_KEY` Actions secret. It builds on GitHub’s macOS runners and uses the same signing and publishing scripts. Check the workflow result and verify the public downloads as above.
