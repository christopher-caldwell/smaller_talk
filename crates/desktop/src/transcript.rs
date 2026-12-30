use gpui::{
    Animation, AnimationExt, AnyElement, ClipboardItem, Context, DispatchPhase, Entity,
    HighlightStyle, IntoElement, MouseMoveEvent, MouseUpEvent, ScrollHandle, Styled,
    Transformation, Window, canvas, div, list, prelude::*, px, rgb,
};
use smaller_talk_application::readable_reply;
use smaller_talk_domain::{
    ChatDelegations, ChatPlan, Delegation, DelegationStatus, Message, MessageOrigin, MessageRole,
    OriginKind, StepStatus,
};
use std::{ops::Range, sync::Arc, time::Duration};
use uuid::Uuid;

use crate::{
    markdown::{MarkdownBlock, MarkdownBlockKind},
    rich_text::{RichText, SharedBlock},
    selection::{self, SharedSelection},
    shell::{ChatViewState, ChatsView, element_id},
    theme::*,
};

/// The transcript row that shows `plan`: the last message of the turn that last changed it,
/// which ends where the next user message begins.
pub(crate) fn plan_host(plan: &ChatPlan, messages: &[Message]) -> Option<usize> {
    if plan.is_empty() {
        return None;
    }
    turn_end(plan.anchor?, messages)
}

/// The key a finished task list's expansion is kept under, apart from any run or answer.
const PLAN_KEY: &str = "task-list";

/// Whether the row at `index` may still be receiving text: the last row while a turn runs.
/// Earlier rows, and every row once the turn ends, are complete.
fn may_still_stream(turn_running: bool, index: usize, rows: usize) -> bool {
    turn_running && index + 1 == rows
}

#[cfg(test)]
mod streaming_tests {
    use super::may_still_stream;

    #[test]
    fn only_the_last_row_of_a_running_turn_may_still_stream() {
        assert!(may_still_stream(true, 3, 4));
        assert!(!may_still_stream(true, 2, 4));
        assert!(!may_still_stream(false, 3, 4));
    }
}

/// The last row of the turn of user message `anchor`, which ends where the next user message
/// begins.
fn turn_end(anchor: Uuid, messages: &[Message]) -> Option<usize> {
    let start = messages.iter().position(|m| m.id == anchor)?;
    let end = messages[start + 1..]
        .iter()
        .position(|m| m.role == MessageRole::User)
        .map_or(messages.len(), |offset| start + 1 + offset);
    Some(end - 1)
}

/// The user message whose turn ends at row `index`, if one does there.
pub(crate) fn turn_ending_at(index: usize, messages: &[Message]) -> Option<Uuid> {
    if messages
        .get(index + 1)
        .is_some_and(|next| next.role != MessageRole::User)
    {
        return None;
    }
    messages
        .get(..=index)?
        .iter()
        .rev()
        .find(|m| m.role == MessageRole::User)
        .map(|m| m.id)
}

/// The rows that show delegated runs: each run after the last message of the turn that
/// started it, so several turns can each show their own.
/// The id a run's report is shown under, apart from every message's.
fn report_id(anchor: Uuid, run: &str) -> Uuid {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    run.hash(&mut hasher);
    let hash = hasher.finish() as u128;
    Uuid::from_u128(anchor.as_u128() ^ (hash << 64 | hash))
}

pub(crate) fn delegation_hosts(delegations: &ChatDelegations, messages: &[Message]) -> Vec<usize> {
    let mut hosts: Vec<_> = delegations
        .runs()
        .iter()
        .filter_map(|run| turn_end(run.anchor, messages))
        .collect();
    hosts.sort_unstable();
    hosts.dedup();
    hosts
}

/// "12.3k tokens · 2.8 s", from whichever figures a run has.
pub(crate) fn delegation_figures(run: &Delegation) -> Option<String> {
    let tokens = run.usage.tokens.map(|tokens| match tokens {
        0..1_000 => format!("{tokens} tokens"),
        1_000..1_000_000 => format!("{:.1}k tokens", tokens as f64 / 1_000.),
        _ => format!("{:.1}M tokens", tokens as f64 / 1_000_000.),
    });
    let duration = run.usage.duration_ms.map(|ms| match ms / 1_000 {
        0..60 => format!("{:.1} s", ms as f64 / 1_000.),
        seconds => format!("{}m {}s", seconds / 60, seconds % 60),
    });
    let figures: Vec<_> = tokens.into_iter().chain(duration).collect();
    (!figures.is_empty()).then(|| figures.join(" · "))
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

fn message_body(width: gpui::Pixels) -> gpui::Div {
    div()
        .w(width)
        .max_w(width)
        .flex_shrink_0()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap_2()
        .py_3()
}
fn user_bubble() -> gpui::Div {
    div()
        .max_w(px(650.))
        .min_w(px(0.))
        .px_3()
        .py_2()
        .rounded_lg()
        .bg(rgb(PANEL_HOVER))
        .text_size(px(15.))
        .line_height(px(24.))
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
        if state.messages.is_empty() && state.extension_rows.is_empty() {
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
                                        state.list.scroll_to_end();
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
        let state = self.states.get(&chat)?;
        let body = if let Some(shown) = state.messages.iter().find(|m| m.id == message) {
            self.displayed_response(shown).0
        } else {
            // A later section of a note that holds several is shown under an id of its own.
            let section = state.messages.iter().find_map(|m| {
                let origin = self.origins.get(&m.id)?;
                crate::notes::sections(origin.kind, &m.body)
                    .into_iter()
                    .enumerate()
                    .find(|(index, _)| crate::notes::section_id(m.id, *index) == message)
                    .map(|(_, section)| section.body)
            });
            // Delegated reports also have their own selectable id.
            section.or_else(|| {
                let run = state
                    .delegations
                    .runs()
                    .iter()
                    .find(|run| report_id(run.anchor, &run.id) == message)?;
                run.report
                    .as_deref()
                    .map(|report| readable_reply(report).into_owned())
            })?
        };
        Some(
            self.states
                .get_mut(&chat)?
                .markdown
                .get_or_parse(message, &body),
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

    fn copy_with_feedback<T: Copy + Eq + 'static>(
        &mut self,
        chat: Uuid,
        target: T,
        copied: fn(&mut ChatViewState) -> &mut Option<T>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        *copied(state) = Some(target);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(current) = this.states.get_mut(&chat).map(copied)
                    && *current == Some(target)
                {
                    *current = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn render_local_message(
        &mut self,
        chat: Uuid,
        req: smaller_talk_domain::ExtensionRequest,
        inactive: bool,
        answer: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use smaller_talk_domain::RequestState;
        let key = format!("local:{inactive}:{answer}:{}:{}", req.extension, req.id);
        let text = if answer {
            req.answer.clone().unwrap_or_default()
        } else {
            req.text.clone()
        };
        // Use selectable transcript text. A local request can never create executable code controls.
        let content = self.text_view(chat, (chat, key.clone()), text.clone(), vec![], vec![], cx);
        let mut body = message_body(self.states[&chat].width);
        let author = if answer { "You" } else { &req.author };
        if answer {
            body = body.items_end().child(user_bubble().child(content));
            if req.state() == RequestState::Answered {
                body = body.child(muted("Waiting for delivery"));
            }
        } else {
            let source = if inactive {
                &req.extension
            } else {
                self.extension
                    .as_ref()
                    .and_then(|e| e.service.panel())
                    .and_then(|id| self.panel.installed().iter().find(|p| p.id == id))
                    .map(|p| p.name.as_str())
                    .unwrap_or("Extension")
            };
            let label = match req.author.split_once(" · ") {
                Some((prefix, rest))
                    if source == prefix || source.starts_with(&format!("{prefix} ")) =>
                {
                    format!("{source} · {rest}")
                }
                _ if req.author == source => req.author.clone(),
                _ => format!("{source} · {}", req.author),
            };
            body = body.child(
                div()
                    .w_full()
                    .border_l_2()
                    .border_color(rgb(ACCENT))
                    .pl_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(rgb(ACCENT)).child(label))
                    .child(div().text_size(px(15.)).line_height(px(24.)).child(content)),
            );
            if !inactive && req.state() == RequestState::Open {
                let target = req.id.clone();
                if self
                    .extension
                    .as_ref()
                    .is_some_and(|ext| ext.open_questions(chat).nth(1).is_some())
                {
                    body = body.child(
                        compact_button(element_id("reply", &req.id), "Reply to this question")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_extension_reply(target.clone(), window, cx)
                            })),
                    );
                }
            }
        }
        div()
            .id(element_id("message", key))
            .role(gpui::Role::Article)
            .aria_label(format!("{author}: {text}"))
            .w_full()
            .min_w(px(0.))
            .px(self.content_inset)
            .flex()
            .flex_col()
            .items_center()
            .child(body)
            .into_any_element()
    }

    fn render_message(
        &mut self,
        chat: Uuid,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = &self.states[&chat].extension_rows;
        let before = rows.partition_point(|item| item.row < index);
        if let Some(entry) = rows.get(before).filter(|item| item.row == index) {
            let requests = if entry.inactive {
                Some(&self.inactive_history)
            } else {
                self.extension.as_ref().map(|e| &e.requests)
            };
            let Some(req) = requests.and_then(|rows| rows.get(entry.request)).cloned() else {
                return div().into_any_element();
            };
            return self.render_local_message(chat, req, entry.inactive, entry.answer, cx);
        }
        let index = index - before;
        let Some(message) = self.states[&chat].messages.get(index) else {
            return div().into_any_element();
        };
        let (message_id, role) = (message.id, message.role);
        let note = self
            .origins
            .get(&message_id)
            .copied()
            .filter(|_| role == MessageRole::User);
        let (text, chip) = if note.is_some() {
            (String::new(), None)
        } else {
            self.displayed_response(message)
        };
        let mut files = self.states[&chat]
            .files
            .get(&message_id)
            .cloned()
            .unwrap_or_default();
        let mut body = message_body(self.states[&chat].width);
        if let Some(origin) = note {
            body = body.child(self.render_note(chat, index, &origin, window, cx));
        } else if role == MessageRole::User {
            let refs = crate::shell::model_notes::references(
                crate::browser::split_comments(&message.body).0,
            );
            let content =
                self.render_markdown_with_notes(chat, message_id, &text, &refs, window, cx);
            let has_text = !text.trim().is_empty();
            body = body
                .items_end()
                .when(has_text, |body| body.child(user_bubble().child(content)));
            if let Some(chip) = chip {
                body = body.child(
                    div()
                        .max_w(px(650.))
                        .min_w(px(0.))
                        .truncate()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(PANEL_HOVER))
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(chip),
                );
            }
            body = body.child(
                button(
                    element_id("message-instructions", message_id),
                    "Instructions",
                )
                .debug_selector(|| "message-instructions".into())
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .px_1()
                .py_0()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.inspect_message_instructions(chat, message_id, window, cx)
                })),
            );
        } else {
            let content = self.render_markdown(chat, message_id, &text, window, cx);
            body = body.child(
                row()
                    .debug_selector(|| format!("assistant-{}", message_id))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(MUTED))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child("Assistant"),
                    )
                    .when(self.showing_shortened(message_id), |header| {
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
        // Images are small tiles in one row; clicking one opens it over the window.
        files.sort_by(|a, b| (a.name.len(), &a.name).cmp(&(b.name.len(), &b.name)));
        let (images, others): (Vec<_>, Vec<_>) =
            files.into_iter().partition(|f| f.preview_path.is_some());
        if !images.is_empty() {
            let mut tiles = row().flex_wrap().max_w_full();
            if role == MessageRole::User {
                tiles = tiles.justify_end();
            }
            for file in images {
                let Some(path) = file.preview_path.clone() else {
                    continue;
                };
                let caption = format!("{} · {} KiB", file.name, file.byte_len.div_ceil(1024));
                let full = (file.path.clone(), caption.clone());
                tiles = tiles.child(
                    div()
                        .id(element_id(
                            "sent-image",
                            format!("{}:{}", message_id, file.id),
                        ))
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(quiet_border())
                        .bg(rgb(PANEL))
                        .overflow_hidden()
                        .cursor_pointer()
                        .tooltip(hint(caption))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.lightbox = Some(full.clone());
                            cx.notify();
                        }))
                        .child(thumbnail(
                            element_id("sent-image-cache", format!("{}:{}", message_id, file.id)),
                            path,
                            100.,
                            100.,
                        )),
                );
            }
            body = body.child(tiles);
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
        if role == MessageRole::Assistant {
            let source = text;
            let copied = self.states[&chat].copied == Some(message_id);
            // The last row of a running turn may still be streaming, so it has no full reply to copy.
            let streaming = may_still_stream(
                self.states[&chat].activity.is_some(),
                index,
                self.states[&chat].messages.len(),
            );
            body = body.child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .when(!streaming, |r| {
                        r.child(
                            button(element_id("copy-response", message_id), "")
                                .aria_label("Copy response")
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
                                    this.copy_with_feedback(
                                        chat,
                                        message_id,
                                        |state| &mut state.copied,
                                        &source,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .children(self.render_read_aloud_button(chat, message_id, cx))
                    .child(self.render_rewrite_controls(chat, message_id, cx)),
            );
        }
        if !self.states[&chat].delegations.is_empty()
            && let Some(anchor) = turn_ending_at(index, &self.states[&chat].messages)
            && let Some(runs) = self.render_delegations(chat, anchor, window, cx)
        {
            body = body.child(runs);
        }
        if self.states[&chat].plan_host() == Some(index) {
            body = body.child(self.render_plan(chat, cx));
        }
        // The transcript's words, for a screen reader: who said it, then what. Built only
        // while assistive technology is connected.
        let reading = window.is_a11y_active().then(|| {
            let who = if role == MessageRole::User {
                "You"
            } else {
                "Assistant"
            };
            let text: String = self
                .displayed_response(&self.states[&chat].messages[index])
                .0;
            format!("{who}: {}", text.chars().take(4000).collect::<String>())
        });
        div()
            .id(element_id("message", message_id))
            .when_some(reading, |row, label| {
                row.role(gpui::Role::Article).aria_label(label)
            })
            .w_full()
            .min_w(px(0.))
            .px(self.content_inset)
            .flex()
            .flex_col()
            .items_center()
            .child(body)
            .into_any_element()
    }

    /// A message an agent wrote: a header for each linked chat it comes from, outside the
    /// body, then only what that chat's agent wrote. The lines meant for the receiving agent
    /// are still sent, but not shown.
    fn render_note(
        &mut self,
        chat: Uuid,
        item: usize,
        origin: &MessageOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = origin.message_id;
        if origin.kind == OriginKind::BackgroundFollowUp {
            // Claude's own reply follows. The stored text was never sent, so only the event
            // that prompted the reply shows.
            return row()
                .debug_selector(|| "background-follow-up".into())
                .gap_1()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(rgb(MUTED))
                .child(icon("task-done").size(px(12.)).text_color(rgb(MUTED)))
                .child("Background task finished")
                .into_any_element();
        }
        let mut card = div()
            .id(element_id("note", message))
            .debug_selector(|| "linked-note".into())
            .w_full()
            .min_w(px(0.))
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(quiet_border())
            .bg(rgb(PANEL))
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(14.))
            .line_height(px(22.));
        let lead = match origin.kind {
            OriginKind::Brief => Some("Brief from"),
            OriginKind::Message => Some("Message from"),
            OriginKind::Question => Some("Question from"),
            OriginKind::Note | OriginKind::BackgroundFollowUp => None,
        };
        let text = &self.states[&chat].messages[item].body;
        for (index, section) in crate::notes::sections(origin.kind, text)
            .into_iter()
            .enumerate()
        {
            let other = section.chat.unwrap_or(origin.origin_chat_id);
            let known = self.chats.iter().find(|c| c.id == other);
            let title = known
                .map(|c| self.display_title(c))
                .or(section.title.clone())
                .unwrap_or_else(|| "A linked chat".into());
            let exists = known.is_some();
            let failed = section.outcome.as_deref() == Some("failed");
            // What another chat answered is already told to the agent here, so it starts
            // folded: the card says that it answered, and the text is one click away.
            let foldable =
                section.outcome.as_deref() == Some("answered") && !section.body.is_empty();
            let key = format!("answer:{}", crate::notes::section_id(message, index));
            let open = !foldable || self.states[&chat].expanded_runs.contains(&key);
            let header = row()
                .gap_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(rgb(MUTED))
                .child(icon("link").size(px(12.)).text_color(rgb(MUTED)))
                .when_some(lead, |row, lead| {
                    row.child(div().flex_shrink_0().child(lead))
                })
                .child(
                    div()
                        .id(element_id("note-chat", format!("{message}:{index}")))
                        .debug_selector(move || format!("note-chat-{index}"))
                        .min_w(px(0.))
                        .truncate()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(if exists { ACCENT } else { TEXT }))
                        .when(exists, |link| {
                            link.cursor_pointer()
                                .hover(|s| s.underline())
                                .tooltip(hint("Open this chat"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_chat(other, None, cx)
                                }))
                        })
                        .child(title),
                )
                .when_some(section.outcome.clone(), |row, outcome| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(PANEL_HOVER))
                            .text_size(px(11.))
                            .text_color(rgb(if failed { DANGER } else { MUTED }))
                            .child(outcome),
                    )
                })
                .when(foldable, |row| {
                    let key = key.clone();
                    row.child(div().flex_1()).child(
                        div()
                            .id(element_id("answer-toggle", format!("{message}:{index}")))
                            .debug_selector(|| "answer-toggle".into())
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(TEXT)))
                            .child(
                                icon(if open { "chevron-down" } else { "chevron" }).size(px(12.)),
                            )
                            .child(if open { "Hide answer" } else { "Show answer" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_answer(chat, &key, item, cx)
                            })),
                    )
                });
            card = card
                .when(index > 0, |card| {
                    card.child(div().h(px(1.)).w_full().bg(quiet_border()))
                })
                .child(header);
            if open && !section.body.is_empty() {
                let id = crate::notes::section_id(message, index);
                card = card.child(self.render_markdown(chat, id, &section.body, window, cx));
            }
        }
        card.into_any_element()
    }

    /// The provider's step list as a checklist card under the turn that last changed it.
    fn render_plan(&mut self, chat: Uuid, cx: &mut Context<Self>) -> AnyElement {
        let steps = self.states[&chat].plan.steps();
        let explanation = self.states[&chat].plan.explanation.clone();
        let done = steps
            .iter()
            .filter(|s| s.status == StepStatus::Completed)
            .count();
        // A turn can end with steps left: the agent asked a question, was stopped or failed, or
        // the app quit. Nothing is running then, so its current step goes back to an open bullet
        // and the header says the list is paused, rather than showing a spinner frozen mid-turn.
        let running = self.states[&chat].activity.is_some();
        let stopped = !running && done < steps.len();
        // A finished list folds to its count; one with steps left stays open.
        let finished = !steps.is_empty() && done == steps.len();
        let open = !finished || self.states[&chat].expanded_runs.contains(PLAN_KEY);
        let count = format!("{done} of {} done", steps.len());
        let header = if finished {
            format!("{count} {}", if open { "⌄" } else { "›" })
        } else if stopped {
            format!("{count} · paused")
        } else {
            explanation.unwrap_or(count)
        };
        // Steps still to do are an open bullet in full ink, the current one spins while the
        // turn runs, and finished ones are a green check with quiet text.
        let mut card = div()
            .w_full()
            .px_4()
            .py_3()
            .rounded_xl()
            .border_1()
            .border_color(quiet_border())
            .bg(rgb(PANEL))
            .flex()
            .flex_col()
            .gap(px(10.))
            .text_size(px(14.))
            .line_height(px(20.))
            .child(
                div()
                    .id(element_id("plan-summary", chat))
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .when(finished, |d| {
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_plan(chat, cx)))
                    })
                    .child(header),
            );
        for (index, step) in steps.into_iter().enumerate().filter(|_| open) {
            let (name, tint, ink) = match step.status {
                StepStatus::Pending => ("task-pending", MUTED, TEXT),
                StepStatus::InProgress if !running => ("task-pending", MUTED, TEXT),
                StepStatus::InProgress => ("task-active", ACCENT, TEXT),
                StepStatus::Completed => ("task-done", ACCENT, MUTED),
            };
            let mark = icon(name).mt(px(2.)).text_color(rgb(tint));
            let mark = if step.status == StepStatus::InProgress && running {
                mark.with_animation(
                    element_id("plan-step", format!("{chat}-{index}")),
                    Animation::new(Duration::from_millis(1000))
                        .repeat()
                        .with_max_fps(30.),
                    |mark, phase| {
                        mark.with_transformation(Transformation::rotate(gpui::radians(
                            phase * std::f32::consts::TAU,
                        )))
                    },
                )
                .into_any_element()
            } else {
                mark.into_any_element()
            };
            card = card.child(
                div()
                    .debug_selector(move || format!("plan-step-{index}"))
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .min_w(px(0.))
                    .child(mark)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(ink))
                            .child(step.text),
                    ),
            );
        }
        card.into_any_element()
    }

    /// One compact row per run of a turn; a row with a report opens to show it.
    fn render_delegations(
        &mut self,
        chat: Uuid,
        anchor: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let runs = self.states[&chat].delegations.runs();
        let first = runs.iter().position(|run| run.anchor == anchor)?;
        let mut list = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(13.))
            .line_height(px(20.));
        for index in first..runs.len() {
            let run = &self.states[&chat].delegations.runs()[index];
            if run.anchor != anchor {
                continue;
            }
            let expanded = self.states[&chat].expanded_runs.contains(&run.id);
            let ring = div()
                .size(px(12.))
                .flex_shrink_0()
                .rounded_full()
                .border_1()
                .flex()
                .items_center()
                .justify_center();
            let (marker, outcome) = match run.status {
                DelegationStatus::Running => (
                    ring.border_color(rgb(ACCENT))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(ACCENT))),
                    None,
                ),
                DelegationStatus::Completed => (
                    ring.border_color(rgb(ACCENT)).bg(rgb(ACCENT)).child(
                        div()
                            .text_size(px(9.))
                            .line_height(px(12.))
                            .text_color(rgb(SELECTED_INK))
                            .child("✓"),
                    ),
                    None,
                ),
                DelegationStatus::Failed => (ring.border_color(rgb(DANGER)), Some("Failed")),
                DelegationStatus::Stopped => (ring.border_color(rgb(MUTED)), Some("Stopped")),
            };
            let details = [
                outcome.map(str::to_owned),
                run.model.clone(),
                delegation_figures(run),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let id = run.id.clone();
            let header = div()
                .id(element_id("delegation", format!("{anchor}:{}", run.id)))
                .flex()
                .items_center()
                .gap_2()
                .min_w(px(0.))
                .px_2()
                .py_1()
                .rounded_md()
                .child(marker)
                .child(
                    div()
                        .min_w(px(0.))
                        .flex_shrink(1.)
                        .truncate()
                        .text_color(rgb(TEXT))
                        .child(run.label.clone()),
                )
                .when(!details.is_empty(), |row| {
                    row.child(
                        div()
                            .min_w(px(0.))
                            .flex_shrink(1.)
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child(details),
                    )
                })
                .when(run.report.is_some(), |row| {
                    row.cursor_pointer()
                        .hover(|row| row.bg(rgb(PANEL_HOVER)))
                        .tooltip(hint(if expanded {
                            "Hide report"
                        } else {
                            "Show report"
                        }))
                        .child(div().flex_1())
                        .child(
                            icon(if expanded { "chevron-down" } else { "chevron" })
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(rgb(MUTED)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_delegation_report(chat, &id, cx)
                        }))
                });
            let mut entry = div().w_full().flex().flex_col().gap_1().child(header);
            if expanded
                && let Some(report) = run
                    .report
                    .as_deref()
                    .map(|report| readable_reply(report).into_owned())
            {
                // Rendered like the reply above it, as the report is usually markdown too.
                let view =
                    self.render_markdown(chat, report_id(anchor, &run.id), &report, window, cx);
                entry = entry.child(
                    div()
                        .ml(px(28.))
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(PANEL))
                        .border_1()
                        .border_color(quiet_border())
                        .child(view),
                );
            }
            list = list.child(entry);
        }
        Some(list.into_any_element())
    }

    /// Fold or unfold an answer card, whose message is item `item` of the list.
    fn toggle_answer(&mut self, chat: Uuid, key: &str, item: usize, cx: &mut Context<Self>) {
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        if !state.expanded_runs.remove(key) {
            state.expanded_runs.insert(key.to_owned());
        }
        state.remeasure_message(item);
        cx.notify();
    }

    pub(crate) fn toggle_plan(&mut self, chat: Uuid, cx: &mut Context<Self>) {
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        if !state.expanded_runs.remove(PLAN_KEY) {
            state.expanded_runs.insert(PLAN_KEY.to_owned());
        }
        if let Some(host) = state.plan_host() {
            state.remeasure_message(host);
        }
        cx.notify();
    }

    fn toggle_delegation_report(&mut self, chat: Uuid, id: &str, cx: &mut Context<Self>) {
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        if !state.expanded_runs.remove(id) {
            state.expanded_runs.insert(id.to_owned());
        }
        for host in state.delegation_hosts() {
            state.remeasure_message(host);
        }
        cx.notify();
    }

    /// Markdown shown as message `message` of the transcript: its blocks are selectable and
    /// copied together.
    fn render_markdown(
        &mut self,
        chat: Uuid,
        message: Uuid,
        body: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        self.render_markdown_with_notes(chat, message, body, &[], window, cx)
    }

    fn render_markdown_with_notes(
        &mut self,
        chat: Uuid,
        message: Uuid,
        body: &str,
        refs: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut next_note = 0;
        let blocks = self
            .states
            .get_mut(&chat)
            .expect("chat exists")
            .markdown
            .get_or_parse(message, body);
        let runs = self.run_blocks(chat, message, &blocks);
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
            let run = runs.iter().find(|run| run.candidate.block == index);
            let rendered = self.render_block(
                chat,
                message,
                index,
                &mut selectable,
                block,
                run,
                window,
                cx,
            );
            let line = div().w_full().min_w(px(0.)).mt(px(gap));
            if let Some((key, title)) = refs.get(next_note)
                && block.text.lines().next()
                    == Some(format!("{} · {title}", next_note + 1).as_str())
            {
                next_note += 1;
                let number = next_note;
                let key = key.clone();
                content = content.child(
                    line.id(element_id("review-note", format!("{message}-{number}")))
                        .cursor_pointer()
                        // Square, so the accent is a straight line with no curled ends.
                        .pl_2()
                        .border_l_2()
                        .border_color(rgb(ACCENT))
                        .hover(|style| style.bg(rgb(COMPOSER)))
                        .aria_label(format!("Show annotation {number} on {title}"))
                        .tooltip(hint("Show on model"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.review_model_note(chat, key.clone(), number, window, cx);
                        }))
                        .child(rendered),
                );
            } else {
                content = content.child(line.child(rendered));
            }
        }
        content.children(self.render_hidden_runs(chat, message, &runs, window, cx))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_block(
        &mut self,
        chat: Uuid,
        message: Uuid,
        index: usize,
        selectable: &mut usize,
        block: &MarkdownBlock,
        run: Option<&crate::shell::RunBlock>,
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
                            .layout_line(line, px(13.), &[style.to_run(line.len())], None)
                            .width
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
                let run_button = run.and_then(|run| self.render_run_button(chat, run, cx));
                let run_panel =
                    run.and_then(|run| self.render_run_panel(chat, run.candidate.key, window, cx));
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
                                crate::theme::row().gap_1().children(run_button).child(
                                    compact_button(
                                        element_id("copy-code", format!("{message}:{index}")),
                                        if copied { "✓ Copied" } else { "Copy" },
                                    )
                                    .text_size(px(12.))
                                    .text_color(rgb(MUTED))
                                    .py_0()
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.copy_with_feedback(
                                                chat,
                                                (message, index),
                                                |state| &mut state.copied_code,
                                                &source,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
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
                    .children(run_panel)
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

impl ChatsView {
    /// The sent image the user clicked, shown large over a dimmed window. Any click or
    /// Escape closes it. The full image is decoded only while this is mounted.
    pub(crate) fn render_lightbox(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (path, caption) = self.lightbox.clone()?;
        // An image has no size of its own to shrink from, so fit it to the window here.
        let view = window.viewport_size();
        let (width, height) = (
            (view.width - px(96.)).max(px(80.)),
            (view.height - px(120.)).max(px(80.)),
        );
        Some(
            div()
                .id("lightbox")
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::rgba(0x000000cc))
                .cursor_pointer()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_8()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.lightbox = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            gpui::image_cache(gpui::retain_all("lightbox-cache")).child(
                                gpui::img(path)
                                    .w(width)
                                    .h(height)
                                    // Without this the image's own ratio replaces the height.
                                    .aspect_ratio(width / height)
                                    .object_fit(gpui::ObjectFit::Contain),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(caption),
                )
                .child(
                    div()
                        .absolute()
                        .top_3()
                        .right_3()
                        .child(icon("close").text_color(rgb(MUTED))),
                )
                .into_any_element(),
        )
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

    #[test]
    fn each_turn_shows_its_own_runs_after_its_last_message() {
        use smaller_talk_domain::{DelegationChange, DelegationUsage};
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
            message(5, MessageRole::User),
        ];
        let start = |id: &str| DelegationChange::Started {
            id: id.into(),
            label: id.into(),
            model: None,
        };
        let mut runs = ChatDelegations::default();
        assert!(delegation_hosts(&runs, &messages).is_empty());
        runs.apply(Uuid::from_u128(1), start("a"));
        runs.apply(Uuid::from_u128(1), start("b"));
        // A turn with no reply yet shows its runs under the user's message.
        runs.apply(Uuid::from_u128(4), start("c"));
        runs.apply(Uuid::from_u128(9), start("lost"));
        assert_eq!(delegation_hosts(&runs, &messages), [2, 3]);
        let anchors: Vec<_> = (0..messages.len())
            .map(|index| turn_ending_at(index, &messages))
            .collect();
        assert_eq!(
            anchors,
            [
                None,
                None,
                Some(Uuid::from_u128(1)),
                Some(Uuid::from_u128(4)),
                Some(Uuid::from_u128(5)),
            ]
        );
        // A reply moves the turn's end, and its runs with it.
        messages.insert(4, message(6, MessageRole::Assistant));
        assert_eq!(delegation_hosts(&runs, &messages), [2, 4]);

        let mut run = runs.get("a").unwrap().clone();
        assert_eq!(delegation_figures(&run), None);
        run.usage = DelegationUsage {
            tokens: Some(26_245),
            tool_calls: Some(2),
            duration_ms: Some(2_807),
        };
        assert_eq!(
            delegation_figures(&run).as_deref(),
            Some("26.2k tokens · 2.8 s")
        );
        run.usage = DelegationUsage {
            tokens: Some(950),
            tool_calls: None,
            duration_ms: Some(125_000),
        };
        assert_eq!(
            delegation_figures(&run).as_deref(),
            Some("950 tokens · 2m 5s")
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
