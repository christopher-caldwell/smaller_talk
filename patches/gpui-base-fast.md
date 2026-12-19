# GPUI Kit Base 0.8.0 app integration

The published `gpui-base` 0.8.0 package has four local changes:

- `Cargo.toml`: make the original core optional and keep it enabled by
  default. Smaller Talk disables that default and selects `gpui-fast`, so
  the application links only one GPUI core.
- `src/input/base/state.rs`: expose `InputBaseState::transact`, using the existing
  undo manager and before/after selection snapshots. Selecting a skill inserts
  delimiter spaces and an identity-bearing inline token as one undoable edit.
- `src/input/base/element.rs`: ignore a deferred scroll offset clamped to stale
  content dimensions when fresh layout has changed them. Long pastes must reveal
  the caret after the composer reaches its row limit.
- `src/input/base/blink_cursor.rs`: the input cursor is steady instead of
  blinking every 500 ms. Each blink repainted the window, and on Apple GPUs any
  repaint keeps about 54 MiB of driver memory wired until roughly a second
  after the last frame. A focused, idle composer therefore held that memory
  indefinitely. The cursor still shows on focus and hides on blur. Tests that
  covered the blink's hidden phase in `state.rs` are replaced by tests that an
  idle focused input does not repaint and keeps its cursor visible. In a paired
  release benchmark on 2026-12-03 (five pairs, M3, 24 GB), the median idle
  footprint with a focused composer fell from 120 to 66 MiB, and after a
  response from 135 to 81 MiB. RSS was unchanged. A second paired run on
  2026-12-05 gave the same figures. See
  `../../benchmarks/results/20261203T195642.095184Z-f2789c3c418b.json` and
  `../../benchmarks/results/20261205T194357.670901Z-316d2f8cce6a.json`.
  Upstream `gpui-base` 0.9.0 added `Theme::cursor_blink`. Its
  `CursorBlink::steady()` behaves the same way, so when this crate is upgraded,
  drop this hunk and set that policy at startup. See
  `../../docs/plans/issue-32-steady-cursor.md`.

The app adapter regression tests exercise native history, token identity, and
long-paste caret visibility. Shortcut bindings and platform input handling remain
upstream. See `../../docs/gpui-kit-migration.md` for verification.
