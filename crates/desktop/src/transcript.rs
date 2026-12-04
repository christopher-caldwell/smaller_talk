use gpui::{
    AnyElement, ClipboardItem, Context, DispatchPhase, Entity, HighlightStyle, IntoElement,
    MouseMoveEvent, MouseUpEvent, ScrollHandle, Styled, Window, canvas, div, list, prelude::*, px,
    rgb,
};
use smaller_talk_domain::{ChatPlan, Message, MessageRole, StepStatus};
use std::{ops::Range, sync::Arc};
use uuid::Uuid;

use crate::{
    markdown::{MarkdownBlock, MarkdownBlockKind},
    rich_text::{RichText, SharedBlock},
    selection::{self, SharedSelection},
    shell::{ChatsView, element_id},
    theme::*,
};

/// The transcript row that shows `plan`: the last message of the turn that last changed it,
/// which ends where the next user message begins.
pub(crate) fn plan_host(plan: &ChatPlan, messages: &[Message]) -> Option<usize> {
    if plan.is_empty() {
        return None;
    }
    let anchor = plan.anchor?;
    let start = messages.iter().position(|m| m.id == anchor)?;
    let end = messages[start + 1..]
        .iter()
        .position(|m| m.role == MessageRole::User)
        .map_or(messages.len(), |offset| start + 1 + offset);
    Some(end - 1)
}

/// Tracks transcript drags at the window level, so a selection keeps following the pointer
/// after it leaves the block where it started. Painted before the transcript's blocks, it also
/// starts the frame's block registry that those blocks fill as they paint.
fn selection_tracker(group: SharedSelection) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            group.borrow_mut().begin_frame();
            let moved = group.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let mut group = moved.borrow_mut();
                let changed = if event.dragging() {
                    group.drag_to(event.position)
                } else {
                    // The button was released where no up event reached the transcript.
                    group.end_drag()
                };
                if changed {
                    window.refresh();
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _| {
                if phase == DispatchPhase::Bubble
                    && event.button == gpui::MouseButton::Left
                    && group.borrow_mut().end_drag()
                {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

impl ChatsView {
    pub(crate) fn render_transcript(
        &mut self,
        id: Uuid,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &self.states[&id];
        if !state.loaded {
            return div()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .child(muted("Loading conversation…"))
                .into_any_element();
        }
        if state.messages.is_empty() {
            return div()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .px_3()
                .text_center()
                .child(div().text_lg().child("Start a conversation"))
                .when(_window.viewport_size().height >= px(600.), |view| {
                    view.child(muted("Choose a model below, then ask a question."))
                })
                .into_any_element();
        }
        let list_state = state.list.clone();
        let tracker = selection_tracker(state.selection.clone());
        let weak = cx.entity().downgrade();
        let conversation = list(list_state, move |index, window, cx| {
            weak.update(cx, |this, cx| this.render_message(id, index, window, cx))
                .unwrap_or_else(|_| div().into_any_element())
        })
        .flex_1()
        .min_h(px(0.));
        div()
            .id("transcript-viewport")
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .w_full()
            .overflow_hidden()
            .relative()
            .flex()
            .flex_col()
            .child(tracker)
            .child(conversation)
            .when(!state.follow, |view| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .h(px(44.))
                        .w_full()
                        .flex()
                        .justify_center()
                        .items_center()
                        .child(
                            compact_button("return-to-latest", "↓  Latest")
                                .bg(rgb(PANEL))
                                .border_color(quiet_border())
                                .tooltip(hint("Return to the latest message and follow new output"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(state) = this.states.get_mut(&id) {
                                        state.follow = true;
                                        state.list.scroll_to(gpui::ListOffset {
                                            item_ix: state.messages.len(),
                                            offset_in_item: px(0.),
                                        });
                                    }
                                    this.save_session();
                                    cx.notify();
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    /// Selectable text with its own selection, outside the transcript's messages.
    pub(super) fn text_view(
        &mut self,
        chat: Uuid,
        key: (Uuid, String),
        text: String,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        links: Vec<(Range<usize>, String)>,
        cx: &mut Context<Self>,
    ) -> Entity<RichText> {
        self.rich_view(chat, key, None, text, highlights, links, cx)
    }

    /// A message's selectable block number `block`, sharing one selection with its siblings.
    #[allow(clippy::too_many_arguments)]
    fn block_view(
        &mut self,
        chat: Uuid,
        key: (Uuid, String),
        block: &mut usize,
        text: String,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        links: Vec<(Range<usize>, String)>,
        cx: &mut Context<Self>,
    ) -> Entity<RichText> {
        let number = *block;
        *block += 1;
        self.rich_view(chat, key, Some(number), text, highlights, links, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn rich_view(
        &mut self,
        chat: Uuid,
        key: (Uuid, String),
        block: Option<usize>,
        text: String,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        links: Vec<(Range<usize>, String)>,
        cx: &mut Context<Self>,
    ) -> Entity<RichText> {
        let state = self.states.get_mut(&chat).expect("chat has a view");
        // Bound view state to recently rendered blocks, including large tables.
        if state.rich.len() > 192 {
            state.rich.clear();
        }
        let owner_key = key.1.clone();
        let message_id = key.0;
        let shared = block.map(|block| SharedBlock {
            group: state.selection.clone(),
            message: message_id,
            block,
        });
        let entity = state
            .rich
            .entry(key)
            .or_insert_with(|| cx.new(RichText::new))
            .clone();
        let weak = cx.entity().downgrade();
        entity.update(cx, |view, _| {
            view.set(text, highlights, links);
            view.coordinate_selection(weak, chat, message_id, owner_key);
            view.share_selection(shared);
        });
        entity
    }

    /// The parsed blocks of a message as the transcript currently displays it.
    fn transcript_blocks(&mut self, chat: Uuid, message: Uuid) -> Option<Arc<[MarkdownBlock]>> {
        let mut shown = self
            .states
            .get(&chat)?
            .messages
            .iter()
            .find(|m| m.id == message)?
            .clone();
        shown.body = self.displayed_response_body(&shown);
        Some(
            self.states
                .get_mut(&chat)?
                .markdown
                .get_or_parse(message, &shown.body),
        )
    }

    pub(crate) fn copy_transcript_selection(&mut self, chat: Uuid, cx: &mut Context<Self>) {
        let Some(selected) = self
            .states
            .get(&chat)
            .and_then(|state| state.selection.borrow().selection)
        else {
            return;
        };
        let Some(blocks) = self.transcript_blocks(chat, selected.message) else {
            return;
        };
        let text = selection::selected_text(&blocks, &selected);
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(crate) fn select_transcript_message(
        &mut self,
        chat: Uuid,
        message: Uuid,
        cx: &mut Context<Self>,
    ) {
        let Some(blocks) = self.transcript_blocks(chat, message) else {
            return;
        };
        if let Some(state) = self.states.get(&chat) {
            state.selection.borrow_mut().selection = selection::whole_message(message, &blocks);
            cx.notify();
        }
    }

    fn render_message(
        &mut self,
        chat: Uuid,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(mut message) = self.states[&chat].messages.get(index).cloned() else {
            return div().into_any_element();
        };
        let comments = if message.role == MessageRole::User {
            crate::browser::split_comments(&message.body).1
        } else {
            0
        };
        message.body = self.displayed_response_body(&message);
        let files = self.states[&chat]
            .files
            .get(&message.id)
            .cloned()
            .unwrap_or_default();
        let mut body = div()
            .w(self.states[&chat].width)
            .max_w(self.states[&chat].width)
            .flex_shrink_0()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_2()
            .py_3();
        let content = self.render_message_markdown(chat, &message, window, cx);
        if message.role == MessageRole::User {
            let has_text = !message.body.trim().is_empty();
            body = body.items_end().when(has_text, |body| {
                body.child(
                    div()
                        .max_w(px(650.))
                        .min_w(px(0.))
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(rgb(PANEL_HOVER))
                        .text_size(px(15.))
                        .line_height(px(24.))
                        .child(content),
                )
            });
            if comments > 0 {
                body = body.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(PANEL_HOVER))
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(crate::browser::annotation_count_label(comments)),
                );
            }
            let message_id = message.id;
            body = body.child(
                button(
                    element_id("message-instructions", message_id),
                    "Instructions",
                )
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .px_1()
                .py_0()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.inspect_message_instructions(chat, message_id, window, cx)
                })),
            );
        } else {
            body = body.child(
                row()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(MUTED))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child("Assistant"),
                    )
                    .when(self.showing_shortened(message.id), |header| {
                        header.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(ACCENT))
                                .child("Shortened"),
                        )
                    }),
            );
            body = body.child(content);
        }
        // Images are small tiles in one row; clicking one shows it larger below the row.
        let mut files = files;
        files.sort_by(|a, b| (a.name.len(), &a.name).cmp(&(b.name.len(), &b.name)));
        let expanded = self.states[&chat].expanded_image.clone();
        let (images, others): (Vec<_>, Vec<_>) =
            files.into_iter().partition(|f| f.preview_path.is_some());
        if !images.is_empty() {
            let mut tiles = row().flex_wrap().max_w_full();
            if message.role == MessageRole::User {
                tiles = tiles.justify_end();
            }
            for file in &images {
                let Some(path) = file.preview_path.clone() else {
                    continue;
                };
                let key = (message.id, file.id.clone());
                let open = expanded.as_ref() == Some(&key);
                tiles = tiles.child(
                    div()
                        .id(element_id(
                            "sent-image",
                            format!("{}:{}", message.id, file.id),
                        ))
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(if open { rgb(ACCENT) } else { quiet_border() })
                        .bg(rgb(PANEL))
                        .overflow_hidden()
                        .cursor_pointer()
                        .tooltip(hint(format!(
                            "{} · {} KiB",
                            file.name,
                            file.byte_len.div_ceil(1024)
                        )))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(state) = this.states.get_mut(&chat) {
                                state.expanded_image = (state.expanded_image.as_ref()
                                    != Some(&key))
                                .then(|| key.clone());
                            }
                            cx.notify();
                        }))
                        .child(thumbnail(
                            element_id("sent-image-cache", format!("{}:{}", message.id, file.id)),
                            path,
                            100.,
                            100.,
                        )),
                );
            }
            body = body.child(tiles);
            if let Some(file) = images.iter().find(|f| {
                expanded
                    .as_ref()
                    .is_some_and(|e| e.0 == message.id && e.1 == f.id)
            }) {
                let key = (message.id, file.id.clone());
                body = body.child(
                    div()
                        .id(element_id(
                            "sent-image-large",
                            format!("{}:{}", message.id, file.id),
                        ))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .max_w_full()
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(state) = this.states.get_mut(&chat)
                                && state.expanded_image.as_ref() == Some(&key)
                            {
                                state.expanded_image = None;
                            }
                            cx.notify();
                        }))
                        .child(
                            // The full image is decoded only while it is shown.
                            gpui::image_cache(gpui::retain_all(element_id(
                                "sent-image-large-cache",
                                format!("{}:{}", message.id, file.id),
                            )))
                            .child(
                                gpui::img(file.path.clone())
                                    .max_w_full()
                                    .max_h(px(480.))
                                    .rounded_md()
                                    .object_fit(gpui::ObjectFit::Contain),
                            ),
                        )
                        .child(format!(
                            "{} · {} KiB",
                            file.name,
                            file.byte_len.div_ceil(1024)
                        )),
                );
            }
        }
        for file in others {
            body = body.child(
                div()
                    .max_w(px(360.))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(quiet_border())
                    .bg(rgb(PANEL))
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(format!(
                        "{} · {} KiB",
                        file.name,
                        file.byte_len.div_ceil(1024)
                    )),
            );
        }
        if message.role == MessageRole::Assistant {
            let source = message.body.clone();
            let message_id = message.id;
            let copied = self.states[&chat].copied == Some(message_id);
            body = body.child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        button(element_id("copy-response", message.id), "")
                            .w(px(28.))
                            .h(px(28.))
                            .px_0()
                            .py_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .tooltip(hint("Copy response"))
                            .when(copied, |b| {
                                b.child(div().text_color(rgb(ACCENT)).child("✓"))
                            })
                            .when(!copied, |b| b.child(icon("copy").text_color(rgb(MUTED))))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    source.clone(),
                                ));
                                if let Some(state) = this.states.get_mut(&chat) {
                                    state.copied = Some(message_id);
                                }
                                cx.notify();
                                cx.spawn(async move |this, cx| {
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_secs(2))
                                        .await;
                                    let _ = this.update(cx, |this, cx| {
                                        if let Some(state) = this.states.get_mut(&chat)
                                            && state.copied == Some(message_id)
                                        {
                                            state.copied = None;
                                        }
                                        cx.notify();
                                    });
                                })
                                .detach();
                            })),
                    )
                    .child(self.render_rewrite_controls(chat, message.id, cx)),
            );
        }
        if self.states[&chat].plan_host() == Some(index) {
            body = body.child(self.render_plan(chat));
        }
        div()
            .id(element_id("message", message.id))
            .w_full()
            .min_w(px(0.))
            .px(self.content_inset)
            .flex()
            .flex_col()
            .items_center()
            .child(body)
            .into_any_element()
    }

    /// The provider's step list as a checklist card under the turn that last changed it.
    fn render_plan(&self, chat: Uuid) -> AnyElement {
        let steps = self.states[&chat].plan.steps();
        let done = steps
            .iter()
            .filter(|s| s.status == StepStatus::Completed)
            .count();
        let mut card = div()
            .w_full()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(quiet_border())
            .bg(rgb(PANEL))
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(13.))
            .line_height(px(20.))
            .child(
                row()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(TEXT))
                            .child("Tasks"),
                    )
                    .child(format!("{done} of {} done", steps.len())),
            );
        for step in steps {
            let ring = div()
                .mt(px(4.))
                .size(px(12.))
                .flex_shrink_0()
                .rounded_full()
                .border_1()
                .flex()
                .items_center()
                .justify_center();
            let (marker, text) = match step.status {
                StepStatus::Pending => (ring.border_color(rgb(MUTED)), div().text_color(rgb(TEXT))),
                StepStatus::InProgress => (
                    ring.border_color(rgb(ACCENT))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(ACCENT))),
                    div()
                        .text_color(rgb(TEXT))
                        .font_weight(gpui::FontWeight::MEDIUM),
                ),
                StepStatus::Completed => (
                    ring.border_color(rgb(ACCENT)).bg(rgb(ACCENT)).child(
                        div()
                            .text_size(px(9.))
                            .line_height(px(12.))
                            .text_color(rgb(SELECTED_INK))
                            .child("✓"),
                    ),
                    div().text_color(rgb(MUTED)).line_through(),
                ),
            };
            card = card.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .min_w(px(0.))
                    .child(marker)
                    .child(text.flex_1().min_w(px(0.)).child(step.text)),
            );
        }
        card.into_any_element()
    }

    fn render_message_markdown(
        &mut self,
        chat: Uuid,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let blocks = self
            .states
            .get_mut(&chat)
            .expect("chat exists")
            .markdown
            .get_or_parse(message.id, &message.body);
        let mut content = div().w_full().min_w(px(0.)).flex().flex_col();
        // Numbers selectable blocks in the order `selection::segments` lists them.
        let mut selectable = 0;
        for (index, block) in blocks.iter().enumerate() {
            let previous = index.checked_sub(1).map(|i| &blocks[i].kind);
            let gap = match (previous, &block.kind) {
                (None, _) => 0.,
                (_, MarkdownBlockKind::Heading(_)) => 14.,
                (Some(MarkdownBlockKind::Heading(_)), _) => 6.,
                (Some(MarkdownBlockKind::ListItem), MarkdownBlockKind::ListItem) => 3.,
                (Some(MarkdownBlockKind::Quote), MarkdownBlockKind::Quote) => 4.,
                _ => 10.,
            };
            content = content.child(div().w_full().min_w(px(0.)).mt(px(gap)).child(
                self.render_block(chat, message.id, index, &mut selectable, block, window, cx),
            ));
        }
        content
    }

    #[allow(clippy::too_many_arguments)]
    fn render_block(
        &mut self,
        chat: Uuid,
        message: Uuid,
        index: usize,
        selectable: &mut usize,
        block: &MarkdownBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &block.kind {
            MarkdownBlockKind::Rule => div()
                .w_full()
                .h(px(1.))
                .my_1()
                .bg(quiet_border())
                .into_any_element(),
            MarkdownBlockKind::Table(alignments) => {
                let columns = alignments.len();
                let widths: Vec<_> = (0..columns)
                    .map(|col| {
                        let longest = block
                            .table_rows
                            .iter()
                            .filter_map(|r| r.get(col))
                            .map(|c| c.text.chars().count())
                            .max()
                            .unwrap_or(10);
                        px((longest as f32 * 7. + 22.).clamp(110., 320.))
                    })
                    .collect();
                let table_width: gpui::Pixels = widths.iter().copied().fold(px(0.), |a, b| a + b);
                let mut table = div()
                    .flex()
                    .flex_col()
                    .w(table_width)
                    .border_1()
                    .border_color(quiet_border())
                    .rounded_md();
                for (row_index, cells) in block.table_rows.iter().enumerate() {
                    let mut row = div()
                        .flex()
                        .w_full()
                        .flex_shrink_0()
                        .when(row_index == 0, |r| {
                            r.bg(rgb(PANEL)).font_weight(gpui::FontWeight::SEMIBOLD)
                        });
                    for (column, cell) in cells.iter().enumerate() {
                        let text = self.block_view(
                            chat,
                            (message, format!("table-{index}-{row_index}-{column}")),
                            selectable,
                            cell.text.clone(),
                            cell.highlights
                                .iter()
                                .map(|(r, s)| (r.clone(), (*s).into()))
                                .collect(),
                            cell.links.clone(),
                            cx,
                        );
                        row = row.child(
                            div()
                                .w(widths.get(column).copied().unwrap_or(px(120.)))
                                .flex_shrink_0()
                                .px(px(10.))
                                .py(px(6.))
                                .border_b_1()
                                .border_r_1()
                                .border_color(quiet_border())
                                .text_size(px(13.))
                                .line_height(px(21.))
                                .when(
                                    alignments.get(column)
                                        == Some(&pulldown_cmark::Alignment::Right),
                                    |c| c.text_right(),
                                )
                                .when(
                                    alignments.get(column)
                                        == Some(&pulldown_cmark::Alignment::Center),
                                    |c| c.text_center(),
                                )
                                .child(text),
                        );
                    }
                    table = table.child(row);
                }
                let scroll = self
                    .states
                    .get_mut(&chat)
                    .expect("chat exists")
                    .horizontal
                    .entry((message, index))
                    .or_default()
                    .clone();
                horizontal_scroller(
                    element_id("table-scroll", format!("{message}:{index}")),
                    &scroll,
                )
                .child(table)
                .into_any_element()
            }
            MarkdownBlockKind::Code(language) => {
                let source = block.text.clone();
                let copied = self.states[&chat].copied_code == Some((message, index));
                let highlights = block
                    .code_highlights
                    .iter()
                    .map(|(r, color)| {
                        (
                            r.clone(),
                            HighlightStyle {
                                color: Some(rgb(*color).into()),
                                ..Default::default()
                            },
                        )
                    })
                    .collect();
                let text = self.block_view(
                    chat,
                    (message, format!("code-{index}")),
                    selectable,
                    block.text.clone(),
                    highlights,
                    vec![],
                    cx,
                );
                let mut style = window.text_style();
                style.font_family = "Menlo".into();
                let code_width = block
                    .text
                    .lines()
                    .map(|line| {
                        window
                            .text_system()
                            .shape_text(
                                line.to_owned().into(),
                                px(13.),
                                &[style.to_run(line.len())],
                                None,
                                None,
                            )
                            .ok()
                            .and_then(|lines| lines.iter().map(|l| l.size(px(22.)).width).max())
                            .unwrap_or(px(0.))
                    })
                    .max()
                    .unwrap_or(px(0.));
                let scroll: ScrollHandle = self
                    .states
                    .get_mut(&chat)
                    .expect("chat exists")
                    .horizontal
                    .entry((message, index))
                    .or_default()
                    .clone();
                div()
                    .w_full()
                    .min_w(px(0.))
                    .rounded_lg()
                    .border_1()
                    .border_color(quiet_border())
                    .bg(rgb(PANEL))
                    .child(
                        crate::theme::row()
                            .px_3()
                            .h(px(30.))
                            .justify_between()
                            .border_b_1()
                            .border_color(quiet_border())
                            .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(
                                if language.is_empty() {
                                    "text".into()
                                } else {
                                    language.clone()
                                },
                            ))
                            .child(
                                compact_button(
                                    element_id("copy-code", format!("{message}:{index}")),
                                    if copied { "✓ Copied" } else { "Copy" },
                                )
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .py_0()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            source.clone(),
                                        ));
                                        if let Some(state) = this.states.get_mut(&chat) {
                                            state.copied_code = Some((message, index));
                                        }
                                        cx.notify();
                                        cx.spawn(async move |this, cx| {
                                            cx.background_executor()
                                                .timer(std::time::Duration::from_secs(2))
                                                .await;
                                            let _ = this.update(cx, |this, cx| {
                                                if let Some(state) = this.states.get_mut(&chat)
                                                    && state.copied_code == Some((message, index))
                                                {
                                                    state.copied_code = None;
                                                }
                                                cx.notify();
                                            });
                                        })
                                        .detach();
                                    },
                                )),
                            ),
                    )
                    .child(
                        horizontal_scroller(
                            element_id("code-scroll", format!("{message}:{index}")),
                            &scroll,
                        )
                        .px_3()
                        .py_2()
                        .child(
                            div()
                                .w(code_width + px(12.))
                                .font_family("Menlo")
                                .text_size(px(13.))
                                .line_height(px(22.))
                                .whitespace_nowrap()
                                .child(text),
                        ),
                    )
                    .into_any_element()
            }
            kind => {
                let text = self.block_view(
                    chat,
                    (message, format!("block-{index}")),
                    selectable,
                    block.text.clone(),
                    block
                        .highlights
                        .iter()
                        .map(|(r, s)| (r.clone(), (*s).into()))
                        .collect(),
                    block.links.clone(),
                    cx,
                );
                let mut view = div()
                    .w_full()
                    .min_w(px(0.))
                    .text_size(px(15.))
                    .line_height(px(24.))
                    .child(text);
                match kind {
                    MarkdownBlockKind::Heading(level) => {
                        view = view
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .line_height(px(match level {
                                1 => 28.,
                                2 => 25.,
                                _ => 24.,
                            }))
                            .text_size(px(match level {
                                1 => 22.,
                                2 => 19.,
                                _ => 17.,
                            }));
                    }
                    MarkdownBlockKind::Quote => {
                        view = view
                            .pl_3()
                            .border_l_2()
                            .border_color(quiet_border())
                            .text_color(rgb(MUTED));
                    }
                    _ => {}
                }
                view.into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{markdown::parse_markdown, selection::SelectionPoint};
    use gpui::{Bounds, Modifiers, MouseButton, Pixels, Render, point};
    use smaller_talk_domain::{PlanChange, PlanStep};

    #[test]
    fn plan_shows_after_the_last_message_of_its_turn() {
        let message = |n: u128, role| Message {
            id: Uuid::from_u128(n),
            chat_id: Uuid::nil(),
            role,
            body: String::new(),
            created_at: chrono::Utc::now(),
        };
        let mut messages = vec![
            message(1, MessageRole::User),
            message(2, MessageRole::Assistant),
            message(3, MessageRole::Assistant),
            message(4, MessageRole::User),
        ];
        let mut plan = ChatPlan::default();
        plan.anchor = Some(Uuid::from_u128(1));
        assert_eq!(
            plan_host(&plan, &messages),
            None,
            "an empty plan shows nowhere"
        );
        plan.apply(PlanChange::Replace(vec![PlanStep {
            text: "Read code".into(),
            ..Default::default()
        }]));
        assert_eq!(plan_host(&plan, &messages), Some(2));
        // The latest turn has no later user message, so its plan follows the newest reply.
        plan.anchor = Some(Uuid::from_u128(4));
        assert_eq!(plan_host(&plan, &messages), Some(3));
        messages.push(message(5, MessageRole::Assistant));
        assert_eq!(plan_host(&plan, &messages), Some(4));
        plan.anchor = Some(Uuid::from_u128(9));
        assert_eq!(
            plan_host(&plan, &messages),
            None,
            "a missing turn shows nowhere"
        );
    }

    struct Blocks {
        group: SharedSelection,
        texts: Vec<Entity<RichText>>,
    }

    impl Render for Blocks {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .flex()
                .flex_col()
                .w(px(400.))
                .p(px(20.))
                .child(selection_tracker(self.group.clone()))
                .children(
                    self.texts
                        .iter()
                        .map(|text| div().mt(px(12.)).child(text.clone())),
                )
        }
    }

    #[gpui::test]
    fn dragging_selects_across_blocks_after_leaving_the_first(cx: &mut gpui::TestAppContext) {
        let message = Uuid::from_u128(7);
        let markdown = parse_markdown("First paragraph\n\n- second item\n- third item");
        let group = SharedSelection::default();
        let (_, cx) = cx.add_window_view(|_, cx| Blocks {
            group: group.clone(),
            texts: markdown
                .iter()
                .enumerate()
                .map(|(block, parsed)| {
                    let text = cx.new(RichText::new);
                    text.update(cx, |text, _| {
                        text.set(parsed.text.clone(), vec![], vec![]);
                        text.share_selection(Some(SharedBlock {
                            group: group.clone(),
                            message,
                            block,
                        }));
                    });
                    text
                })
                .collect(),
        });
        cx.run_until_parked();
        let bounds: Vec<Bounds<Pixels>> = {
            let painted = group.borrow().painted_bounds();
            assert_eq!(
                painted.iter().map(|(block, _)| *block).collect::<Vec<_>>(),
                [0, 1, 2],
                "every block registers its layout once per frame"
            );
            painted.into_iter().map(|(_, bounds)| bounds).collect()
        };
        let none = Modifiers::none();
        let start = point(bounds[0].left(), bounds[0].center().y);

        cx.simulate_mouse_down(start, MouseButton::Left, none);
        // Between the second and third blocks, outside every block's hitbox.
        let gap = point(bounds[1].center().x, bounds[1].bottom() + px(6.));
        cx.simulate_mouse_move(gap, MouseButton::Left, none);
        let head = |group: &SharedSelection| group.borrow().selection.unwrap().head;
        assert_eq!(
            head(&group),
            SelectionPoint {
                block: 1,
                byte: markdown[1].text.len()
            }
        );

        let below = point(bounds[2].right() + px(40.), bounds[2].bottom() + px(200.));
        cx.simulate_mouse_move(below, MouseButton::Left, none);
        cx.simulate_mouse_up(below, MouseButton::Left, none);
        let selected = group.borrow().selection.unwrap();
        assert!(!selected.dragging);
        assert_eq!(selected.anchor, SelectionPoint::default());
        assert_eq!(
            selection::selected_text(&markdown, &selected),
            "First paragraph\n\n•  second item\n•  third item"
        );

        // A click without a drag leaves nothing selected.
        let click = point(bounds[1].left() + px(5.), bounds[1].center().y);
        cx.simulate_mouse_down(click, MouseButton::Left, none);
        cx.simulate_mouse_up(click, MouseButton::Left, none);
        assert!(!group.borrow().has_selection());
        assert_eq!(group.borrow().selection.unwrap().anchor.block, 1);
    }
}
