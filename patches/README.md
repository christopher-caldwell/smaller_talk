# Local dependency fixes

`vendor/` is a local copy of five upstream crates used by the workspace's
`[patch.crates-io]` overrides. Downloaded source is ignored by Git. Only the
application's changes, their notes, and pinned checksums live here.

Run `just deps` or `python3 scripts/prepare_dependencies.py` to restore the sources.
Python 3, `curl`, and `patch` are required. On Apple silicon Macs it also restores the pinned
sherpa-onnx static libraries for Read aloud into `vendor/sherpa-onnx` (see [Read aloud](../docs/read-aloud.md)). The setup script uses cached Cargo archives or
downloads exact versions from crates.io, verifies archive SHA-256 checksums,
applies these patches, and verifies the resulting source tree. It preserves the
upstream licenses and copies the patch notes to each restored directory.
`PATCHES.md` notes are excluded from source tree checksums.

| Directory | Package | Local changes |
| --- | --- | --- |
| `vendor/gpui-fast` | `gpui-fast` 0.1.10 | [Frame and text memory controls](gpui-fast.md) |
| `vendor/gpui-fast-apple` | `gpui-fast-apple` 0.1.10 | [Two Metal drawables and typed color spaces](gpui-fast-apple.md) |
| `vendor/gpui-fast-macos` | `gpui-fast-macos` 0.1.10 | [Idle overlay rendering](gpui-fast-macos.md) |
| `vendor/gpui-base-fast` | `gpui-base` 0.8.0 | [Fast core selection, input transactions, paste scrolling, and a steady cursor](gpui-base-fast.md) |
| `vendor/taffy-0.14` | `taffy` 0.14.0 | [Drop removed layout contexts](taffy-0.14.md) |

The Fast backend uses separate vendor directories. Running `just deps` on an
existing checkout leaves the previous `vendor/gpui`, `vendor/gpui-apple`,
`vendor/gpui-base`, and `vendor/taffy` directories untouched.

Setup verifies existing directories and refuses to overwrite source edits. When
updating a patch, preserve your edited directory, regenerate the diff against the
pinned archive, and update `dependencies.json` with the new patched tree checksum.
When upgrading a crate, update its version and archive checksum too. Reconstruct
the dependencies in an empty directory with `--vendor-dir PATH`, compare them
with your working copies, and run the relevant regression tests before committing.

`Cargo.lock` stays tracked for reproducible resolution. `.sqlx/` stays tracked for
offline SQL query validation. Build outputs (`target/`), dependency copies
(`vendor/`, `node_modules/`, Python environments), caches, and local development
artifacts (`.dev/`) are ignored.
