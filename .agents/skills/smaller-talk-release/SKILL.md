---
name: smaller-talk-release
description: Prepare, publish, resume, verify or troubleshoot a Smaller Talk macOS release using the repository’s local just recipes.
---

# Smaller Talk releases

Use the [just recipes](../../../justfile) from the repository root on the local Apple Silicon Mac. Pass the numeric version without a leading `v`. See the [release guide](../../../docs/releases.md) for setup, version bumps and embedded phone assets.

## Choose the command

- **Prepare a release PR.** Update the workspace version and lockfile, commit the intended changes and run `just release-prepare <version>` in a clean worktree. This runs the build checks and isolated smoke test without signing or publishing. Stop before publication for a preparation or merge-only request.
- **Publish an authorized release.** From the clean merged commit on upstream main, run `just release <version>` in the same worktree. It publishes immediately after signing. The recipe checks whether the prepared build can be reused and rebuilds when needed. Skip a separate preparation run if the version is already merged.
- **Resume an authorized release.** Keep the release record and artifacts in `target/`. Resolve the reported issue and rerun `just release <version>` in that worktree.
- **Verify only.** Confirm the requested version is already public with a read-only release lookup before running `just release <version>` at its tagged commit. If it is missing, a draft, or its status is uncertain, stop and report that status. The recipe can publish an unpublished release.

## Let the recipe own the release

Leave key retrieval, signing, tagging, draft uploads, publication and public verification to the recipe. Do not run those steps separately, write a one-off wrapper, or dispatch GitHub Actions. If a recipe is missing or broken, identify the checkout or automation issue and fix it at the source when authorized.

If 1Password approval times out, preserve the build and give the maintainer the exact command and working directory to resume when present. Never ask them to paste a key. Leave conflicting tags and assets untouched.

Report the command outcome and any remaining gap. Include the tagged commit and release link when verified. If verification fails after publication, distinguish a public release awaiting verification from an unpublished build.
