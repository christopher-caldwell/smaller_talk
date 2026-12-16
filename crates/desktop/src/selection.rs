//! Text selection that spans the Markdown blocks of one transcript message.
//!
//! Each rendered block is its own `RichText` view. A message's blocks share one
//! `SelectionGroup`, so a drag can start in one paragraph and end in a later list item.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{Bounds, Pixels, Point, TextLayout, point, px};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

use crate::markdown::{MarkdownBlock, MarkdownBlockKind};

/// A byte offset in one selectable block. Blocks are numbered in render order within a
/// message; table cells count individually in row-major order and rules are skipped.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct SelectionPoint {
    pub block: usize,
    pub byte: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageSelection {
    pub message: Uuid,
    pub anchor: SelectionPoint,
    pub head: SelectionPoint,
    pub dragging: bool,
}

impl MessageSelection {
    pub fn collapsed(message: Uuid, at: SelectionPoint) -> Self {
        Self {
            message,
            anchor: at,
            head: at,
            dragging: true,
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.head
    }

    fn ordered(&self) -> (SelectionPoint, SelectionPoint) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    /// The selected bytes of `block`, snapped to grapheme boundaries of `text`.
    pub fn range_in(&self, message: Uuid, block: usize, text: &str) -> Option<Range<usize>> {
        if message != self.message {
            return None;
        }
        let (start, end) = self.ordered();
        if block < start.block || block > end.block {
            return None;
        }
        let from = if block == start.block { start.byte } else { 0 };
        let to = if block == end.block {
            end.byte
        } else {
            text.len()
        };
        let range = boundary(text, from)..boundary(text, to);
        (range.start < range.end).then_some(range)
    }
}

/// The nearest grapheme boundary at or before `byte`.
pub fn boundary(text: &str, byte: usize) -> usize {
    if byte == 0 || byte >= text.len() {
        return byte.min(text.len());
    }
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .take_while(|i| *i <= byte)
        .last()
        .unwrap_or(0)
}

/// A selectable block's text and the separator placed before it when copied after another block.
#[derive(Debug, PartialEq)]
pub struct Segment<'a> {
    pub text: &'a str,
    pub separator: &'static str,
}

/// The selectable blocks of a parsed message, in the order the transcript numbers them.
pub fn segments(blocks: &[MarkdownBlock]) -> Vec<Segment<'_>> {
    let mut out = Vec::new();
    let mut previous: Option<&MarkdownBlockKind> = None;
    for block in blocks {
        match &block.kind {
            MarkdownBlockKind::Rule => {}
            MarkdownBlockKind::Table(_) => {
                for (row_index, row) in block.table_rows.iter().enumerate() {
                    for (column, cell) in row.iter().enumerate() {
                        let separator = match (row_index, column) {
                            (_, 1..) => "\t",
                            (1.., 0) => "\n",
                            (0, 0) => "\n\n",
                        };
                        out.push(Segment {
                            text: &cell.text,
                            separator,
                        });
                    }
                }
            }
            kind => {
                let separator = match (previous, kind) {
                    (Some(MarkdownBlockKind::ListItem), MarkdownBlockKind::ListItem)
                    | (Some(MarkdownBlockKind::Quote), MarkdownBlockKind::Quote) => "\n",
                    _ => "\n\n",
                };
                out.push(Segment {
                    text: &block.text,
                    separator,
                });
            }
        }
        previous = Some(&block.kind);
    }
    out
}

/// Plain text for the selected part of a message.
pub fn selected_text(blocks: &[MarkdownBlock], selection: &MessageSelection) -> String {
    let mut out = String::new();
    let mut started = false;
    for (block, segment) in segments(blocks).iter().enumerate() {
        if let Some(range) = selection.range_in(selection.message, block, segment.text) {
            if started {
                out.push_str(segment.separator);
            }
            out.push_str(&segment.text[range]);
            started = true;
        }
    }
    out
}

/// A selection over the whole message.
pub fn whole_message(message: Uuid, blocks: &[MarkdownBlock]) -> Option<MessageSelection> {
    let segments = segments(blocks);
    let last = segments.len().checked_sub(1)?;
    Some(MessageSelection {
        message,
        anchor: SelectionPoint::default(),
        head: SelectionPoint {
            block: last,
            byte: segments[last].text.len(),
        },
        dragging: false,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Placement {
    Start,
    Inside,
    End,
}

/// Choose the block for a pointer position. `blocks` are in selection order.
/// Between blocks the pointer snaps to the end of the earlier block; above or below the
/// message it clamps to the message's first or last block.
fn pick_block(
    blocks: &[(usize, Bounds<Pixels>)],
    position: Point<Pixels>,
) -> Option<(usize, Placement)> {
    let first = blocks.first()?;
    let in_row = blocks
        .iter()
        .filter(|(_, b)| b.top() <= position.y && position.y <= b.bottom())
        .min_by(|(_, a), (_, b)| {
            horizontal_distance(a, position.x).total_cmp(&horizontal_distance(b, position.x))
        });
    if let Some((block, _)) = in_row {
        return Some((*block, Placement::Inside));
    }
    if position.y < first.1.top() {
        return Some((first.0, Placement::Start));
    }
    blocks
        .iter()
        .rev()
        .find(|(_, b)| b.bottom() < position.y)
        .map(|(block, _)| (*block, Placement::End))
}

fn horizontal_distance(bounds: &Bounds<Pixels>, x: Pixels) -> f32 {
    if x < bounds.left() {
        (bounds.left() - x).into()
    } else if x > bounds.right() {
        (x - bounds.right()).into()
    } else {
        0.
    }
}

/// The byte under `position` in a laid-out block, clamped into the block's bounds.
pub fn index_in_layout(layout: &TextLayout, position: Point<Pixels>) -> usize {
    let bounds = layout.bounds();
    // The bottom pixel row of a wrapped line maps to the start of its logical line in GPUI.
    let bottom = (bounds.bottom() - px(0.5)).max(bounds.top());
    let clamped = point(
        position.x.clamp(bounds.left(), bounds.right()),
        position.y.clamp(bounds.top(), bottom),
    );
    layout
        .index_for_position(clamped)
        .unwrap_or_else(|closest| closest)
}

/// Selection shared by every transcript block of one chat, with the block layouts painted in
/// the current frame for hit-testing drags that leave the starting block.
#[derive(Default)]
pub struct SelectionGroup {
    pub selection: Option<MessageSelection>,
    painted: Vec<(Uuid, usize, TextLayout)>,
}

pub type SharedSelection = Rc<RefCell<SelectionGroup>>;

impl SelectionGroup {
    pub fn begin_frame(&mut self) {
        self.painted.clear();
    }

    pub fn register(&mut self, message: Uuid, block: usize, layout: TextLayout) {
        self.painted.push((message, block, layout));
    }

    pub fn clear(&mut self) {
        self.selection = None;
    }

    #[cfg(test)]
    pub fn painted_bounds(&self) -> Vec<(usize, Bounds<Pixels>)> {
        self.painted
            .iter()
            .map(|(_, block, layout)| (*block, layout.bounds()))
            .collect()
    }

    /// Whether the user is selecting or has selected text in the transcript.
    pub fn has_selection(&self) -> bool {
        self.selection
            .is_some_and(|selection| selection.dragging || !selection.is_collapsed())
    }

    /// Move the dragged end of the selection. Returns whether it changed.
    pub fn drag_to(&mut self, position: Point<Pixels>) -> bool {
        let Some(selection) = self.selection.as_mut().filter(|s| s.dragging) else {
            return false;
        };
        let mut blocks: Vec<_> = self
            .painted
            .iter()
            .filter(|(message, _, _)| *message == selection.message)
            .map(|(_, block, layout)| (*block, layout))
            .collect();
        blocks.sort_by_key(|(block, _)| *block);
        blocks.dedup_by_key(|(block, _)| *block);
        let bounds: Vec<_> = blocks
            .iter()
            .map(|(block, layout)| (*block, layout.bounds()))
            .collect();
        let Some((block, placement)) = pick_block(&bounds, position) else {
            return false;
        };
        let layout = blocks
            .iter()
            .find(|(candidate, _)| *candidate == block)
            .map(|(_, layout)| *layout)
            .expect("picked block was painted");
        let byte = match placement {
            Placement::Start => 0,
            Placement::End => layout.len(),
            Placement::Inside => index_in_layout(layout, position),
        };
        let head = SelectionPoint { block, byte };
        let changed = selection.head != head;
        selection.head = head;
        changed
    }

    /// Stop dragging. Returns whether a drag was in progress.
    pub fn end_drag(&mut self) -> bool {
        match self.selection.as_mut() {
            Some(selection) if selection.dragging => {
                selection.dragging = false;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_markdown;
    use gpui::size;

    fn point_at(block: usize, byte: usize) -> SelectionPoint {
        SelectionPoint { block, byte }
    }

    fn selection(anchor: SelectionPoint, head: SelectionPoint) -> MessageSelection {
        MessageSelection {
            message: Uuid::nil(),
            anchor,
            head,
            dragging: false,
        }
    }

    #[test]
    fn ranges_cover_first_middle_and_last_blocks_in_either_direction() {
        let forward = selection(point_at(1, 3), point_at(3, 2));
        let backward = selection(point_at(3, 2), point_at(1, 3));
        for selection in [forward, backward] {
            let id = Uuid::nil();
            assert_eq!(selection.range_in(id, 0, "zero"), None);
            assert_eq!(selection.range_in(id, 1, "first"), Some(3..5));
            assert_eq!(selection.range_in(id, 2, "middle"), Some(0..6));
            assert_eq!(selection.range_in(id, 3, "last"), Some(0..2));
            assert_eq!(selection.range_in(id, 4, "after"), None);
            assert_eq!(selection.range_in(Uuid::from_u128(1), 2, "middle"), None);
        }
    }

    #[test]
    fn ranges_clamp_and_snap_to_graphemes() {
        let text = "a👩‍💻b";
        let inside_emoji = selection(point_at(0, 2), point_at(0, text.len() - 2));
        assert_eq!(inside_emoji.range_in(Uuid::nil(), 0, text), None);
        let past_end = selection(point_at(0, 0), point_at(0, 99));
        assert_eq!(past_end.range_in(Uuid::nil(), 0, text), Some(0..text.len()));
    }

    #[test]
    fn selection_boundaries_do_not_split_grapheme_clusters() {
        let text = "a👩‍💻b";
        let grapheme_start = 1;
        let grapheme_end = text.len() - 1;

        assert_eq!(boundary(text, grapheme_start + 1), grapheme_start);
        assert_eq!(boundary(text, grapheme_end - 1), grapheme_start);
        assert_eq!(boundary(text, grapheme_end), grapheme_end);
    }

    #[test]
    fn copied_text_joins_blocks_with_their_separators() {
        let blocks = parse_markdown(
            "Intro text.\n\n- one\n- two\n\n---\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```",
        );
        let parts: Vec<_> = segments(&blocks)
            .into_iter()
            .map(|s| (s.separator, s.text.to_owned()))
            .collect();
        assert_eq!(
            parts,
            [
                ("\n\n", "Intro text.".to_owned()),
                ("\n\n", "•  one".to_owned()),
                ("\n", "•  two".to_owned()),
                ("\n\n", "A".to_owned()),
                ("\t", "B".to_owned()),
                ("\n", "1".to_owned()),
                ("\t", "2".to_owned()),
                ("\n\n", "fn main() {}\n".to_owned()),
            ]
        );

        let all = whole_message(Uuid::nil(), &blocks).unwrap();
        assert_eq!(
            selected_text(&blocks, &all),
            "Intro text.\n\n•  one\n•  two\n\nA\tB\n1\t2\n\nfn main() {}\n"
        );
        let partial = selection(point_at(0, 6), point_at(2, "•  t".len()));
        assert_eq!(selected_text(&blocks, &partial), "text.\n\n•  one\n•  t");
    }

    #[test]
    fn pointer_positions_pick_blocks_between_and_beyond_them() {
        let block =
            |top: f32, left: f32| Bounds::new(point(px(left), px(top)), size(px(100.), px(20.)));
        // A paragraph, then a two-cell table row, then a final paragraph.
        let blocks = [
            (0, block(0., 0.)),
            (1, block(40., 0.)),
            (2, block(40., 120.)),
            (3, block(80., 0.)),
        ];
        let at = |x: f32, y: f32| pick_block(&blocks, point(px(x), px(y)));
        assert_eq!(at(10., -5.), Some((0, Placement::Start)));
        assert_eq!(at(10., 10.), Some((0, Placement::Inside)));
        assert_eq!(at(10., 30.), Some((0, Placement::End)));
        assert_eq!(at(150., 50.), Some((2, Placement::Inside)));
        assert_eq!(at(110., 50.), Some((1, Placement::Inside)));
        assert_eq!(at(10., 70.), Some((2, Placement::End)));
        assert_eq!(at(400., 85.), Some((3, Placement::Inside)));
        assert_eq!(at(10., 500.), Some((3, Placement::End)));
        assert_eq!(pick_block(&[], point(px(0.), px(0.))), None);
    }

    #[test]
    fn drags_only_move_an_active_selection() {
        let mut group = SelectionGroup::default();
        assert!(!group.drag_to(point(px(1.), px(1.))));
        assert!(!group.end_drag());

        let mut selection = MessageSelection::collapsed(Uuid::nil(), point_at(0, 2));
        assert!(group.selection.replace(selection).is_none());
        assert!(
            group.has_selection(),
            "a drag in progress counts as selecting"
        );
        assert!(group.end_drag());
        assert!(
            !group.has_selection(),
            "a click without a drag selects nothing"
        );

        selection.head = point_at(1, 0);
        selection.dragging = false;
        group.selection = Some(selection);
        assert!(group.has_selection());
        group.clear();
        assert!(!group.has_selection());
    }
}
