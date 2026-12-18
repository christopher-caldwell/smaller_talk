# Plan: select response text across more than one line (#22)

Issue: https://github.com/christopher-caldwell/smaller_talk/issues/22. A drag selection for copying cannot extend past one line.

## Cause

There are two causes, and the fix needs both:

1. **Each Markdown block has its own selection.** `ChatsView::text_view` (`crates/desktop/src/transcript.rs:103`) creates one `RichText` entity for each paragraph, heading, list item, quote, code block and table cell. Each entity has its own `TextSelection` (`crates/desktop/src/rich_text.rs:22`). On mouse-down, `coordinate_with_siblings` clears every other block's selection, so a selection can never cover two blocks. In a typical response, each bullet and short paragraph is its own block, so to the user the limit looks like "one line".
2. **A drag stops updating once the pointer leaves the starting block.** `RichText` updates the caret in `on_mouse_move`. GPUI only calls that listener while the element's hitbox is hovered (`vendor/gpui/src/elements/div.rs:303-312`). When the drag leaves the block, the caret stops moving.

A paragraph that wraps onto several lines is a single `StyledText`, so selection across its wrapped lines already works while the pointer stays inside it.

There is also a minor edge case. With the pointer exactly on the bottom pixel row of a wrapped line, `LineLayout::_index_for_position` (`vendor/gpui/src/text_system/line_layout.rs`) can return `Err(0)`. The caret then jumps to the start of the logical line. The new hit-testing should clamp `y` inside the line before calling it.

## Approach

Move selection out of the individual `RichText` entities into a selection for the whole message, owned by `ChatsView`.

1. **Selection model** (new `crates/desktop/src/selection.rs`, pure Rust with no GPUI):
   - `SelectionPoint { message: Uuid, block: usize, byte: usize }`. `block` is the block's position in render order within the message. Table cells count in row-major order.
   - `TranscriptSelection { anchor, head, dragging }` stored in the chat's view state. Because it lives there, it survives the `state.rich.clear()` eviction once more than 192 entities exist (`transcript.rs:114`).
   - `ordered()`, `range_in(block, len) -> Option<Range<usize>>`, and `copy_text(blocks) -> String`. `copy_text` puts a blank line between paragraphs and headings, a newline between list items and code lines, a tab between table cells, and a newline between table rows. It reads the text from the parsed `MarkdownCache` blocks, not from the entities, so blocks scrolled out of the virtualized list still copy.
2. **Block registry for hit-testing:**
   - During render, `text_view` records `(message, block_index) -> TextLayout` for each block it creates. The `TextLayout` comes from `StyledText::layout()`, which has bounds after prepaint. Clear the registry when the frame starts.
   - `hit_test(position) -> SelectionPoint`: choose the block whose bounds contain `y`. Between blocks, snap to the end of the previous block or the start of the next one. Above or below the message, clamp to its first or last block. Clamp `x` and `y` into the line before calling `index_for_position`, which also handles the edge case above.
3. **Window-level drag tracking:**
   - While `dragging`, register `window.on_mouse_event::<MouseMoveEvent>` and `MouseUpEvent` from the transcript's paint pass. One option is a `canvas` child of the transcript list. These listeners have no hitbox check, so movement over the gaps between blocks, the bubble padding or outside the list still updates `head`.
   - Optional: when the pointer is held near the top or bottom of the list viewport, scroll the list automatically.
4. **`RichText` becomes a view of the shared selection:**
   - Remove its `TextSelection`. It reads `range_in(block, text.len())` from the owner to draw highlights.
   - Mouse-down sets `anchor = head = hit_test(position)` and `dragging = true`. Keep the current double-click word selection, the `TextSelection::boundary` grapheme snapping, and the click-to-open behaviour for links and file links (mouse-up with an empty selection).
   - `Copy` on the `ResponseText` key context writes `copy_text` to the clipboard. `SelectAll` selects the whole message instead of a single block.
5. **Keep the existing callers working:**
   - `shell/rewriting.rs:183` uses `has_selection` to gate rewriting. It should ask the chat's `TranscriptSelection` instead.
   - `shell/instructions.rs:535` (`clear_selection`) should reset the shared selection.
   - The approval-command text (`interactions.rs:149`) is selectable outside the transcript. It keeps its own selection: give it a separate owner key, or leave its current single-block behaviour in place.

## Scope

- **In:** selection across blocks within one message, for both assistant and user messages: paragraphs, headings, list items, quotes, code blocks and table cells.
- **Decide before implementing:** whether a selection can span several messages, such as a user prompt and the reply to it. The model allows it because a point names its message, but message order then has to come from `state.messages`, and blocks of messages that are not rendered still have to copy correctly. Suggestion: ship selection within one message first and add cross-message selection as a follow-up.
- **Out:** copying rich text or Markdown source. Copy produces plain text, and the existing "Copy response" button still copies the source.

## Tests

- **Unit tests** in `selection.rs`: ordering when the anchor comes after the head, `range_in` for the first, middle and last blocks, `copy_text` separators for each block kind, and grapheme snapping (move the existing tests from `rich_text.rs`).
- **GPUI test** (`crates/desktop/tests`, with the `VisualTestContext` harness used by `composer.rs` and `shell/activity.rs`): render an assistant message with a paragraph, two list items and a code block. Mouse down in the paragraph, move to the second list item (outside the starting hitbox), mouse up, and dispatch `Copy`. The clipboard should contain the expected text. Also check that a click on a link with no drag still opens it.
- **Manual check** in a disposable app (`SMALLER_TALK_DATA_DIR`): drag across bullets, across a code block, out the bottom of the window, upward from a later block to an earlier one, and with Cmd+A. Run the rewrite-selection flow too.
- Run the [lint and test checks](../development.md#checks).

## Files

`crates/desktop/src/rich_text.rs`, `crates/desktop/src/transcript.rs`, new `crates/desktop/src/selection.rs`, `crates/desktop/src/shell.rs` (chat view state), `crates/desktop/src/shell/rewriting.rs`, `crates/desktop/src/shell/instructions.rs`, and the tests listed above.
