---
name: smaller-talk-release
description: Prepare, publish, resume, verify or troubleshoot a Smaller Talk macOS release using the repository’s local just recipes.
---

# Smaller Talk releases

Use the [just recipes](../../../justfile) from the repository root on the local Apple Silicon Mac. Pass the numeric version without a leading `v`. See the [release guide](../../../docs/releases.md) for setup, version bumps and embedded phone assets.

## Choose the command

- **Prepare a release PR.** Update the workspace version and lockfile, commit the intended changes and run `just release-prepare <version>` in a clean worktree. This runs the build checks, isolated smoke test and complete offline memory suite without signing or publishing. Stop before publication for a preparation or merge-only request.
- **Publish an authorized release.** From the clean merged commit on upstream main, run `just release <version>` in the same worktree. It publishes immediately after signing. The recipe checks whether the prepared build can be reused and rebuilds when needed. Skip a separate preparation run if the version is already merged.
- **Resume an authorized release.** Keep the release record and artifacts in `target/` and the recorded suite under `.dev/memory-bench/`. Resolve the reported issue and rerun `just release <version>` in that worktree.
- **Verify only.** Confirm the requested version is already public with a read-only release lookup before running `just release <version>` at its tagged commit. If it is missing, a draft, or its status is uncertain, stop and report that status. The recipe can publish an unpublished release.

## Hand off preparation

For a preparation-only request, run `just release-prepare <version>` even if the version bump already landed. Use a clean worktree containing the release recipes and benchmark controls. Follow the [handoff checklist](../../../docs/releases.md#hand-off-a-prepared-build). Confirm the receipt and report belong to the packaged build. Report the worktree, commit, DMG, report and whether the tested tree has reached upstream main. Keep an unmerged candidate local until a merge is authorized. Do not recommend an older signing shortcut.

## Let the recipe own the release

Leave key retrieval, signing, tagging, draft uploads, publication and public verification to the recipe. Do not run those steps separately, write a one-off wrapper, or dispatch GitHub Actions. If a recipe is missing or broken, identify the checkout or automation issue and fix it at the source when authorized.

The publish recipe uses the `smaller-talk` alias in `op-handoff` for both the DMG and speech helper. If signing access fails, preserve the build, run `op-handoff check`, and use `op-handoff guide signing with-file` for recovery. Once access is restored, rerun the same recipe in the same worktree. Keep signing keys and private lookups out of the release handoff. Leave conflicting tags and assets untouched.

Use `just benchmark --only scroll navigation resize` or other [scenario filters](../../../docs/memory-benchmark.md) for development checks only. Release preparation must complete every offline scenario on the same build.

Report the command outcome and any remaining gap. Include the app-only idle, sampled send peak and post-history footprint in MiB, plus the scroll, navigation and resize peaks. Confirm browser and command checks completed. Memory is informational until a budget is agreed. Do not rerun a completed benchmark just to report its results. Include the tagged commit and release link when verified. If verification fails after publication, distinguish a public release awaiting verification from an unpublished build.
