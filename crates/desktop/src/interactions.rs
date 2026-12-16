use crate::{
    shell::{ChatsView, element_id},
    theme::*,
};
use gpui::{AnyElement, Context, IntoElement, div, prelude::*, px, rgb};
use smaller_talk_domain::{
    ApprovalAction, ApprovalPresentation, InteractionKind, LinkedChatPreview,
};
use uuid::Uuid;

impl ChatsView {
    pub(crate) fn render_interaction(
        &mut self,
        id: Uuid,
        max_height: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (request, answers, editors, expanded, interaction_scroll, submitted_user) = {
            let state = self.states.get(&id)?;
            let pending = state.pending.as_ref()?;
            (
                pending.request.clone(),
                pending.answers.clone(),
                pending.editors.clone(),
                pending.details,
                state.interaction_scroll.clone(),
                state.submitted_user.unwrap_or_default(),
            )
        };
        let start_chat = match &request.kind {
            InteractionKind::Approval(presentation) => presentation.linked_chat.clone(),
            _ => None,
        };
        let heading = if start_chat.is_some() {
            "Start a linked chat?".to_owned()
        } else if let InteractionKind::Approval(presentation) = &request.kind
            && presentation.action == ApprovalAction::AskChat
        {
            String::new()
        } else {
            request.title.clone()
        };
        // Both chats are named in the app's green, so neither is mistaken for the other.
        let asking = match &request.kind {
            InteractionKind::Approval(presentation)
                if presentation.action == ApprovalAction::AskChat =>
            {
                let name = |label: &str| {
                    div()
                        .text_color(rgb(ACCENT))
                        .child(ask_field(presentation, label))
                };
                Some(
                    row()
                        .flex_wrap()
                        .gap_x_1()
                        .child(name("From"))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(rgb(MUTED))
                                .child("wants to ask"),
                        )
                        .child(name("To")),
                )
            }
            _ => None,
        };
        let card = div()
            .id(element_id(
                "provider-interaction",
                format!("{id}:{}:{}", submitted_user, request.id),
            ))
            .w_full()
            .max_w(px(800.))
            .max_h(max_height)
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(quiet_border())
            .bg(rgb(PANEL))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .map(|title| match asking {
                        Some(asking) => title.child(asking),
                        None => title.child(heading),
                    }),
            );
        // Only the request body scrolls. Keep its title and native decision actions
        // reachable together, including when the composer shares a short window.
        let mut details = div()
            .id("interaction-body")
            .w_full()
            .min_h(px(0.))
            .max_h((max_height - px(76.)).max(px(40.)))
            .overflow_y_scroll()
            .track_scroll(&interaction_scroll)
            .px_3()
            .py_1()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(13.))
            .line_height(px(20.));
        let mut actions = row().flex_shrink_0().flex_wrap().gap_1().px_2().py_1();
        match &request.kind {
            InteractionKind::Questions(questions) => {
                for (index, question) in questions.iter().enumerate() {
                    details = details.child(div().child(question.prompt.clone()));
                    let editor = &editors[index];
                    let custom_answer = !editor.read(cx).content().trim().is_empty();
                    let mut options = row().gap_1().flex_wrap();
                    for option in &question.options {
                        let selected = (question.multiple || !custom_answer)
                            && answers
                                .get(&question.id)
                                .is_some_and(|a| a.contains(option));
                        let question_id = question.id.clone();
                        let option = option.clone();
                        let multiple = question.multiple;
                        let editor = editor.clone();
                        options = options.child(
                            compact_button(
                                element_id("question-option", format!("{index}:{option}")),
                                option.clone(),
                            )
                            .border_1()
                            .border_color(if selected {
                                rgb(ACCENT)
                            } else {
                                quiet_border()
                            })
                            .when(selected, |b| b.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(pending) =
                                        this.states.get_mut(&id).and_then(|s| s.pending.as_mut())
                                    {
                                        let answers =
                                            pending.answers.entry(question_id.clone()).or_default();
                                        if multiple {
                                            if let Some(i) =
                                                answers.iter().position(|a| *a == option)
                                            {
                                                answers.remove(i);
                                            } else {
                                                answers.push(option.clone());
                                            }
                                        } else {
                                            *answers = vec![option.clone()];
                                            editor.update(cx, |editor, cx| editor.reset(cx));
                                        }
                                    }
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    details = details.child(options).child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(quiet_border())
                            .bg(rgb(BACKGROUND))
                            .child(editors[index].clone()),
                    );
                }
                if request.deferred {
                    details = details.child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child("Your answer is sent as your next message."),
                    );
                    actions = actions
                        .child(
                            compact_button("submit-answers", "Send answer")
                                .bg(rgb(PANEL_HOVER))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                                ),
                        )
                        .child(
                            compact_button("dismiss-question", "Dismiss")
                                .text_color(rgb(MUTED))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.respond(id, false, cx)),
                                ),
                        );
                } else {
                    actions = actions.child(
                        compact_button("submit-answers", "Continue")
                            .bg(rgb(PANEL_HOVER))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                            ),
                    );
                }
            }
            InteractionKind::Approval(_) if let Some(preview) = start_chat => {
                details = details
                    .child(
                        start_chat_summary(&preview).debug_selector(|| "start-chat-summary".into()),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(22.))
                            .when(!expanded, |brief| brief.line_clamp(4))
                            .child(preview.brief.clone()),
                    );
                if expanded {
                    details = details.child(
                        div()
                            .debug_selector(|| "start-chat-tool".into())
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .font_family("Menlo")
                            .child(format!("{} from {}", preview.tool, preview.server)),
                    );
                }
                actions = actions
                    .child(
                        compact_button("approve-request", "Start chat")
                            .debug_selector(|| "start-chat".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                            ),
                    )
                    .child(
                        compact_button("decline-request", "Decline")
                            .text_color(rgb(MUTED))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, false, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(details_toggle(id, expanded, None, cx));
            }
            InteractionKind::Approval(presentation)
                if presentation.action == ApprovalAction::AskChat =>
            {
                details = details.child(
                    div()
                        .debug_selector(|| "ask-chat-question".into())
                        .text_size(px(14.))
                        .line_height(px(22.))
                        .when(!expanded, |question| question.line_clamp(3))
                        .child(format!(
                            "\u{201c}{}\u{201d}",
                            ask_field(presentation, "Question")
                        )),
                );
                if expanded {
                    details = details.child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(
                        format!(
                            "{}, {}. {}",
                            ask_field(presentation, "Provider"),
                            ask_field(presentation, "Project"),
                            presentation.explanation.clone().unwrap_or_default()
                        ),
                    ));
                }
                actions = actions
                    .child(
                        compact_button("approve-request", presentation.allow_label.clone())
                            .debug_selector(|| "approve-request".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                            ),
                    )
                    .child(
                        compact_button("decline-request", "Decline")
                            .text_color(rgb(MUTED))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, false, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(details_toggle(id, expanded, None, cx));
            }
            InteractionKind::Approval(presentation) => {
                let arguments_index =
                    presentation.fields.len() + usize::from(presentation.explanation.is_some());
                for field in &presentation.fields {
                    let selectable_command =
                        presentation.action == ApprovalAction::Command && field.label == "Command";
                    let command = field.value.clone();
                    let command_view = selectable_command.then(|| {
                        self.text_view(
                            id,
                            (submitted_user, format!("approval-command:{}", request.id)),
                            command,
                            vec![],
                            vec![],
                            cx,
                        )
                    });
                    details = details.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .line_height(px(16.))
                                    .text_color(rgb(MUTED))
                                    .child(field.label.clone()),
                            )
                            .child(
                                div()
                                    .when(field.monospace, |d| d.font_family("Menlo"))
                                    .when(selectable_command, |d| {
                                        d.px_2().py_1().rounded_md().bg(rgb(BACKGROUND))
                                    })
                                    .child(if let Some(text) = command_view {
                                        text.into_any_element()
                                    } else {
                                        div().child(field.value.clone()).into_any_element()
                                    }),
                            ),
                    );
                }
                if let Some(explanation) = &presentation.explanation {
                    details =
                        details.child(div().text_color(rgb(MUTED)).child(explanation.clone()));
                }
                actions = actions
                    .child(
                        compact_button("approve-request", presentation.allow_label.clone())
                            .debug_selector(|| "approve-request".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                            ),
                    )
                    .child(
                        compact_button("decline-request", "Decline")
                            .text_color(rgb(MUTED))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, false, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .child(details_toggle(id, expanded, Some(arguments_index), cx));
                if expanded {
                    let arguments = presentation.raw_arguments.clone();
                    let arguments_view = self.text_view(
                        id,
                        (submitted_user, format!("approval-arguments:{}", request.id)),
                        arguments,
                        vec![],
                        vec![],
                        cx,
                    );
                    details = details.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child("Original arguments"),
                            )
                            .child(
                                div()
                                    .p_2()
                                    .rounded_md()
                                    .bg(rgb(BACKGROUND))
                                    .font_family("Menlo")
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .child(arguments_view),
                            ),
                    );
                }
            }
            InteractionKind::LeavePlan { detail } => {
                details = details.child(div().child(detail.clone()));
                actions = actions
                    .child(
                        compact_button("leave-plan", "Leave Plan mode")
                            .bg(rgb(PANEL_HOVER))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                            ),
                    )
                    .child(
                        compact_button("keep-planning", "Keep planning")
                            .text_color(rgb(MUTED))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.respond(id, false, cx)),
                            ),
                    );
            }
        }
        Some(card.child(details).child(actions).into_any_element())
    }
}

/// "Write fizzbuzz.py · Codex, GPT-6.2-Sol": the chat a `start_chat` request would start.
pub(crate) fn start_chat_summary(preview: &LinkedChatPreview) -> gpui::Div {
    let title = if preview.title.is_empty() {
        "Untitled chat".to_owned()
    } else {
        preview.title.clone()
    };
    summary_line(title, start_chat_caption(preview))
}

/// One field of an `ask_chat` card, empty if it has none.
fn ask_field(presentation: &ApprovalPresentation, label: &str) -> String {
    presentation
        .fields
        .iter()
        .find(|field| field.label == label)
        .map_or_else(String::new, |field| field.value.clone())
}

/// A chat's title and what it runs as, on one line.
fn summary_line(title: String, caption: Option<String>) -> gpui::Div {
    row()
        .min_w(px(0.))
        .gap_1()
        .items_baseline()
        .text_size(px(14.))
        .line_height(px(22.))
        .child(div().min_w(px(0.)).truncate().child(title))
        .when_some(caption, |line, caption| {
            line.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child(format!("· {caption}")),
            )
        })
}

/// The provider and model the new chat would get, as the app worked them out, or failing
/// that, as the agent asked for them.
pub(crate) fn start_chat_caption(preview: &LinkedChatPreview) -> Option<String> {
    let provider = preview.provider_label.clone().or_else(|| {
        preview.requested_provider.as_deref().map(|key| match key {
            "claude" => "Claude".to_owned(),
            "codex" => "Codex".to_owned(),
            other => other.to_owned(),
        })
    });
    let model = preview
        .model_label
        .clone()
        .or_else(|| preview.requested_model.clone());
    match (provider, model) {
        (Some(provider), Some(model)) => Some(format!("{provider}, {model}")),
        (Some(one), None) | (None, Some(one)) => Some(one),
        (None, None) => None,
    }
}

/// Shows or hides an approval's details; `reveal` is the body item to scroll to on opening.
fn details_toggle(
    id: Uuid,
    expanded: bool,
    reveal: Option<usize>,
    cx: &mut Context<ChatsView>,
) -> gpui::Stateful<gpui::Div> {
    compact_button("approval-details", "")
        .debug_selector(|| "approval-details".into())
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(12.))
        .text_color(rgb(MUTED))
        .child(icon(if expanded { "chevron-down" } else { "chevron" }).size(px(12.)))
        .child(if expanded { "Hide details" } else { "Details" })
        .on_click(cx.listener(move |this, _, _, cx| {
            let opened =
                if let Some(pending) = this.states.get_mut(&id).and_then(|s| s.pending.as_mut()) {
                    pending.details = !pending.details;
                    pending.details
                } else {
                    false
                };
            if opened
                && let Some(item) = reveal
                && let Some(state) = this.states.get(&id)
            {
                state.interaction_scroll.scroll_to_top_of_item(item);
            }
            cx.notify();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caption_prefers_what_the_chat_will_get() {
        let mut preview = LinkedChatPreview {
            requested_provider: Some("codex".into()),
            requested_model: Some("gpt-6.2-sol".into()),
            ..Default::default()
        };
        assert_eq!(
            start_chat_caption(&preview).as_deref(),
            Some("Codex, gpt-6.2-sol")
        );
        preview.provider_label = Some("Codex".into());
        preview.model_label = Some("GPT-6.2-Sol".into());
        assert_eq!(
            start_chat_caption(&preview).as_deref(),
            Some("Codex, GPT-6.2-Sol")
        );
        assert_eq!(start_chat_caption(&LinkedChatPreview::default()), None);
    }
}
