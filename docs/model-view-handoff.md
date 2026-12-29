# Smaller Talk handoff for Model View and the next macOS release

Updated December 29, 2026. Start on `feat/model-view-annotations`. The next task is to verify that annotation editing works with the actual Model View installation on the destination Mac. **0.9.4 is already public.** The feature branch is unmerged and still declares 0.9.4. No new release version has been selected.

## Pick up on another Mac

From an existing Smaller Talk clone, fetch the remote branch. If the checkout has local work, leave it in place and use a separate worktree.

```sh
git fetch origin
git worktree add -b review/model-view ../smaller-talk-model-review origin/feat/model-view-annotations
cd ../smaller-talk-model-review
git status -sb
git log --oneline origin/main..HEAD
git merge-tree --write-tree origin/main HEAD
```

Use a fresh local branch and directory for that command. If already working on the feature branch, fetch and inspect its status instead. A zero exit from `merge-tree` means Git found no conflicts. Recheck after main moves. Follow [Mac setup](development.md) for rustup, Xcode tools, just and patched dependencies.

The development build shares the installed app's data by default. Use a disposable profile and test project for manual checks. The following subshell keeps the profile override out of later release commands.

```sh
(
  SMALLER_TALK_DATA_DIR="$(mktemp -d)" || exit 1
  export SMALLER_TALK_DATA_DIR
  printf 'Test profile %s\n' "$SMALLER_TALK_DATA_DIR"
  just db-setup && just run
)
```

Install or register the matching Model View panel in that profile with an isolated model store. This repository contains the Smaller Talk host changes. The external viewer, its registration, personal history, signing credentials and earlier Mac's build receipts do not travel with this branch.

## What shipped

[0.9.4](https://github.com/christopher-caldwell/smaller_talk/releases/tag/v0.9.4) was built and signed locally at `aac94bf`. All four downloads and both signatures were verified. The desktop updater running a 0.9.3 check discovered 0.9.4.

- Unpaired project panels can open before the first message. The project-only manifest still receives only the project. An explicit `include_chat_id` opt-in exposes a UUID that survives first send. Switching or discarding drafts isolates panel state.
- Extension and browser dividers can reverse direction across WebKit and release over the web view. Interactions starting inside WebKit remain native.
- Local release recipes, the release skill and full offline memory suite shipped together. The older one-off signing command bypasses the new workflow. Retire it.

## What is on this branch

| Commit | Change |
| --- | --- |
| `e90a660` | Route plain Command-C, X, V and A to the focused native child, including WebKit. Keep composer shortcuts when the composer has focus. |
| `c17cbf9` | Edit draft comments, preserve original selection snapshots, display numbered annotations in transcripts, and click to review a selection. Send ordered marks and review generations to an opted-in, unpaired `model-view` panel. |

These changes were ported from Preview onto released main. Do not copy the old Preview checkout wholesale. Its older draft eligibility check would block project-only panels before first send.

The feature code passed workspace lint and 636 tests with 11 ignored. The merge simulation against `aac94bf` produced the exact tested tree. Those checks cover snapshot editing, transcript presentation and the existing panel regressions. The real viewer and native clipboard interactions still need manual verification on this branch.

## Before merging

1. **Resolve the history location first.** [The host implementation](../crates/desktop/src/shell/model_notes.rs) at `c17cbf9` recognizes project-relative `History/Selections/<key>.json`. Check the actual panel manifest, selection format and store on the destination machine. A separate local worktree on the original Mac had uncommitted work on `fix/registered-model-annotations` for a registered `--store` and chat/model bindings. That work was outside the pushed feature as of this handoff. Check `git branch -r --list 'origin/fix/registered-model-annotations'` and coordinate with its owner before duplicating it. If the viewer uses a different store, resolve that mismatch before shipping. A path in message text must never authorize file access.
2. **Exercise the real viewer.** Attach two selections, edit one, cancel, then save a multiline comment. Confirm the original file, geometry, second selection and composer text stay intact. Send once, reopen the chat and click each numbered reference. Check that the right model and selection appear. Remove and reorder draft selections and confirm numbering stays in sync. Dismissing a review should hold until a new click. See the [marks protocol](local-panel.md#model-view-preview-annotations).
3. **Check isolation and native input.** Switch chats and discard a draft with a panel open. Check for stale notes or highlights. Try a project-only panel before first send and repeat with UUID opt-in. Test copy, cut, paste and select all in WebKit and the composer. Drag the divider to maximum width, reverse repeatedly, release over WebKit and interact with the page.
4. **Record the result.** Run `just format-check`, `just lint`, `just test` and `just memory-bench-test` after any fixes. Record the viewer version, registration mode, tested commit and outstanding failures in the review. Push changes to the intended feature branch and recheck merge compatibility. Keep publication separate from the feature review.

## Prepare and publish the next version locally

Follow the [release guide](releases.md) and [Smaller Talk release skill](../.agents/skills/smaller-talk-release/SKILL.md). Use an Apple Silicon Mac with a visible desktop, at least 40 GB free for a fresh build, the pinned Rust toolchain, Python 3.11+, Minisign and authenticated GitHub CLI. Set up 1Password CLI desktop integration if the signing key is held there. Use GitHub for source and release hosting. Do not dispatch Actions.

1. Agree on the version and feature scope. In the release PR, bump the workspace version in `Cargo.toml`, run `just deps` and `cargo metadata --format-version 1 > /dev/null`, then review and commit the lockfile and manifest. Rebuild embedded phone assets if the phone UI changed. Start from a clean committed tree.
2. Set `VERSION` to the agreed numeric version without a leading `v`. Run `just release-prepare "$VERSION"`. This runs lint, tests, packaging, an isolated DMG smoke test and the complete offline suite against the packaged executable. Stop here for preparation only. Check the report and preserve `target/release-<version>.json`, the DMG, speech helper and the recorded `.dev/memory-bench/` directory together. A fresh Mac needs its own preparation.
3. Once approved, merge the release PR. In the same prepared worktree run `git fetch origin main`, `git switch --detach origin/main` and `git status -sb`. Verify the exact merged commit and clean tree. The recipe reuses matching artifacts or rebuilds when inputs change.
4. **Only when authorized to publish**, run `just release "$VERSION"`. This publishes immediately after signing. Approve the 1Password document request locally if prompted. The recipe handles signatures, tag, uploads, publication, public downloads and updater verification. Never paste the key into chat. If interrupted, preserve the files and rerun the same recipe in the same worktree. Investigate conflicting tags or assets without moving them.
5. Report the tag, commit, public link, signature and updater results. Distinguish published-but-unverified from unpublished if a check fails. Record the app-only memory results and browser and command outcomes.

## Performance baseline and follow-up

The packaged 0.9.4 run completed eight launches. These are app-only physical footprint measurements in MiB on the original Mac.

| Idle | Send peak | After history | Scroll peak | Navigation peak | Resize peak |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 69.88 | 98.27 | 101.61 | 118.70 | 94.66 | 112.42 |

Browser annotation and WebKit shutdown passed, as did command execution, stopping and cleanup. The [committed benchmark history](../benchmarks/results/README.md) includes earlier comparison and development runs. Keep those separate from the packaged figures above.

- Run `just benchmark --only scroll navigation resize` for focused checks. Available filters are `playback`, `scroll`, `navigation`, `resize`, `browser` and `commands`. Run `just benchmark` for all six scenarios. Release preparation requires three playback launches and one of each other scenario. A filtered run cannot qualify a release.
- Collect comparable repeated measurements on the same hardware before choosing a memory budget. Track closed-tab retention after repeated history and resize cycles alongside the roughly 70 MiB idle baseline. No numeric failure threshold has been agreed. Missing measurements and failed scenarios already block preparation.
- The [benchmark](memory-benchmark.md) measures memory using native app handlers and GPUI frames. Trackpad inertia, frame pacing, sustained-use CPU and real AppKit routing remain separate follow-up work. The live provider workload is optional and can consume quota.
