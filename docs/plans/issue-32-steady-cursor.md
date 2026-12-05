# Plan: steady text cursor to stop idle GPU memory use

A focused, idle text field keeps about 54 MiB of GPU driver memory in use, because its cursor blinks.

## Cause

`gpui-base` 0.8.0 blinks the input cursor every 500 ms (`vendor/gpui-base/src/input/base/blink_cursor.rs`). Each blink notifies the input's view, and the window draws a frame.

On Apple GPUs, any frame makes the driver hold about 49 MiB of working memory (24 blocks of 2 MiB) plus about 4 MiB of smaller blocks for the process. About a second after the last frame, the driver frees some of it and marks the rest reclaimable. Physical footprint then drops by about 54 MiB. A blink every 500 ms never gives it that second, so a focused window holds the memory for as long as it sits idle.

The memory is owned by the process but never mapped into it, so RSS does not show it. A minimal Swift Metal app reproduces the same 54 MiB rise and fall after a single frame. That rules out GPUI, the two-drawable patch and the path or MSAA textures.

The October 23 build (c8a10d6) had no blinking cursor and idled at about 63 MiB even when focused. The blink arrived with the GPUI Kit migration (38641dd, 2026-10-25).

## Scope

Every text field in the app is a `Composer` (`crates/desktop/src/composer.rs`) wrapping `gpui-base`'s `InputState`. That covers the chat composer, the single-line fields, the instructions editor and the browser pane's fields, so all of them get the steady cursor. The OTP input shares the same cursor type, but the app does not use it.

- **In:** the cursor shows while the input is focused and the window is active, and hides on blur. Nothing repaints while it sits idle.
- **Out:** the repository panel refreshes and redraws every 3 seconds while it is open and focused (`crates/desktop/src/shell.rs`, the loop after `load_chat`). That keeps the same driver memory in use while the panel is open. It deserves its own change.

## Approach

Patch `gpui-base` 0.8.0 locally, in `patches/gpui-base.patch`:

- `BlinkCursor::start` shows the cursor.
- `stop` hides it.
- `pause` does nothing, because a focused cursor is already visible and an unfocused one must stay hidden.
- It notifies only when visibility changes, and there are no timers.

### Upstream

Upstream added `Theme::cursor_blink` in `gpui-base` 0.9.0 (2026-11-02). Its `CursorBlink::steady()` has the same behaviour as this patch: show on focus, hide on blur, no blink or pause timers, and an unfocused cursor stays hidden. The current release is 0.12.0.

Adopting it now would mean upgrading `gpui-pre` from 0.3.9 to at least 0.3.11 and re-porting the memory patches in `vendor/gpui` and `vendor/gpui-apple`. That is a separate migration that needs its own benchmarks. When it happens, drop the `blink_cursor.rs` hunk and set `Theme::global_mut(cx).cursor_blink = CursorBlink::steady()` at startup.

An idle timeout was considered: upstream's `with_idle_timeout`, or blinking for a few seconds after activity and then stopping. It keeps the familiar blink briefly, but it repaints during every timeout window, adds timer state, and gives the same steady caret once idle. Since the steady cursor was acceptable, it was not used.

## Tests

- `blink_cursor.rs` unit tests check four things:
  - a started cursor stays visible for 10 s with no repaints;
  - repeated starts and keystrokes repaint once;
  - a cursor that was never started stays hidden when input arrives;
  - stopping hides the cursor until the next start.
- `state.rs`:
  - `test_idle_focused_input_keeps_a_steady_cursor` checks that a focused input does not notify for 10 s and keeps its cursor through a consumed shortcut and a multi-cursor action;
  - `test_mouse_down_shows_cursor` keeps the old check that a press shows the caret immediately.
  - Three tests that covered the blink's hidden phase are removed.
- `cargo test --workspace --locked`, clippy and rustfmt.
- `gpui-base`'s own test suite (`cargo test --locked --features test-support --lib` in `vendor/gpui-base`, with a target directory outside `vendor/`).
- Rebuild `vendor/` from the pinned archives with `python3 scripts/prepare_dependencies.py`, which verifies the new tree checksum.
- Manual check in a disposable app:
  - the caret appears on focus, stays solid while idle, moves while typing, and disappears when the window or field loses focus;
  - footprint stays at the low state while the composer sits focused.
- Paired release benchmark against the blinking build (`just bench --offline --baseline-binary ...`).

## Files

`patches/gpui-base.patch`, `patches/gpui-base.md`, `patches/README.md`, `patches/dependencies.json`, `docs/gpui-kit-migration.md`, and the benchmark records under `benchmarks/results/`.
