use crate::{
    shell::{ChatsView, Decision, element_id, is_typed},
    theme::*,
};
use gpui::{AnyElement, Context, IntoElement, div, prelude::*, px, rgb};
use smaller_talk_domain::{
    ApprovalAction, ApprovalPresentation, FieldKind, FormField, InteractionKind, LinkedChatPreview,
};
use uuid::Uuid;

impl ChatsView {
    pub(crate) fn render_interaction(
        &mut self,
        id: Uuid,
        max_height: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.visible_request(id)?;
        let request = pending.request.clone();
        let answers = pending.answers.clone();
        let editors = pending.editors.clone();
        let expanded = pending.details;
        let pending_serial = pending.serial;
        let held = pending.form_values(cx);
        let attempted = pending.attempted;
        let state = &self.states[&id];
        let saving_answer = state.enqueue_pending;
        let interaction_scroll = state.interaction_scroll.clone();
        let submitted_user = state.submitted_user.unwrap_or_default();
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
            InteractionKind::OpenLink(link) => {
                Some(server_heading(&link.server, "asks you to open a link"))
            }
            InteractionKind::Form(form) => {
                Some(server_heading(&form.server, "asks for your input"))
            }
            _ => None,
        };
        let card = div()
            .id(element_id(
                "provider-interaction",
                format!("{id}:{}:{}", submitted_user, request.id),
            ))
            .debug_selector(|| "interaction-card".into())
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
            .debug_selector(|| "interaction-body".into())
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
                    actions = actions
                        .child(
                            compact_button(
                                "submit-answers",
                                if saving_answer {
                                    "Sending…"
                                } else {
                                    "Send answer"
                                },
                            )
                            .bg(rgb(PANEL_HOVER))
                            .tab_stop(!saving_answer)
                            .when(!saving_answer, |button| {
                                button.on_click(
                                    cx.listener(move |this, _, _, cx| this.respond(id, true, cx)),
                                )
                            }),
                        )
                        .child(
                            compact_button("dismiss-question", "Dismiss")
                                .text_color(rgb(MUTED))
                                .tab_stop(!saving_answer)
                                .when(!saving_answer, |button| {
                                    button.on_click(cx.listener(move |this, _, _, cx| {
                                        this.respond(id, false, cx)
                                    }))
                                }),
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
                let answer = |approved| {
                    let card = request.id.clone();
                    cx.listener(move |this, _, _, cx| {
                        this.answer_offer(id, &card, approved);
                        cx.notify();
                    })
                };
                actions = actions
                    .child(
                        compact_button("approve-request", presentation.allow_label.clone())
                            .debug_selector(|| "approve-request".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(answer(true)),
                    )
                    .child(
                        compact_button("decline-request", "Decline")
                            .text_color(rgb(MUTED))
                            .on_click(answer(false)),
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
            InteractionKind::OpenLink(link) => {
                let serial = pending_serial;
                details = details.child(message_text(&link.message)).child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .child(format!("Opens {}", link.host)),
                );
                let act = |decision| {
                    cx.listener(move |this, _, _, cx| {
                        this.respond_elicitation(id, serial, decision, cx)
                    })
                };
                let open =
                    { cx.listener(move |this, _, _, cx| this.open_request_link(id, serial, cx)) };
                actions = actions
                    .child(
                        compact_button("open-link", "Open in browser")
                            .debug_selector(|| "open-link".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(open),
                    )
                    .child(
                        compact_button("link-finished", "I've finished")
                            .debug_selector(|| "link-finished".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(act(Decision::Accept)),
                    )
                    .child(
                        compact_button("decline-request", "Decline")
                            .debug_selector(|| "elicit-decline".into())
                            .text_color(rgb(MUTED))
                            .on_click(act(Decision::Decline)),
                    )
                    .child(
                        compact_button("dismiss-request", "Dismiss")
                            .debug_selector(|| "elicit-dismiss".into())
                            .text_color(rgb(MUTED))
                            .on_click(act(Decision::Cancel)),
                    );
            }
            InteractionKind::Form(form) => {
                let serial = pending_serial;
                details = details.child(message_text(&form.message));
                let errors = if attempted {
                    form.collect(&held).err().unwrap_or_default()
                } else {
                    Default::default()
                };
                let action = form.action_field().map(|field| field.key.clone());
                for (index, field) in form.fields.iter().enumerate() {
                    let mut block = div().flex().flex_col().gap_1();
                    block = block.child(div().font_weight(gpui::FontWeight::MEDIUM).child(
                        format!("{}{}", field.title, if field.required { " *" } else { "" }),
                    ));
                    if let Some(help) = &field.description {
                        block = block.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .child(help.clone()),
                        );
                    }
                    let chosen = held.get(&field.key).cloned().unwrap_or_default();
                    block = block.child(if is_typed(&field.kind) {
                        let typed = div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(quiet_border())
                            .bg(rgb(BACKGROUND))
                            .child(editors[index].clone());
                        // Nothing typed means unset, so an intended empty value is its own choice.
                        let blank = editors[index].read(cx).content().is_empty();
                        let empty_set = chosen.first().is_some_and(String::is_empty);
                        if blank && accepts_empty(field) {
                            let key = field.key.clone();
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(typed)
                                .child(
                                    compact_button(
                                        element_id("form-empty", key.clone()),
                                        if empty_set {
                                            "Empty value (click to clear)"
                                        } else {
                                            "Use an empty value"
                                        },
                                    )
                                    .debug_selector({
                                        let name = format!("form-empty-{key}");
                                        move || name
                                    })
                                    .border_1()
                                    .border_color(if empty_set {
                                        rgb(ACCENT)
                                    } else {
                                        quiet_border()
                                    })
                                    .text_color(rgb(MUTED))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.choose_form_value(id, serial, &key, "", false, cx)
                                        },
                                    )),
                                )
                                .into_any_element()
                        } else {
                            typed.into_any_element()
                        }
                    } else {
                        let options: Vec<(String, String)> = match &field.kind {
                            FieldKind::Boolean => {
                                vec![("true".into(), "Yes".into()), ("false".into(), "No".into())]
                            }
                            FieldKind::Choice(options) | FieldKind::Choices { options, .. } => {
                                options
                                    .iter()
                                    .map(|option| (option.value.clone(), option.label.clone()))
                                    .collect()
                            }
                            _ => vec![],
                        };
                        let multiple = matches!(field.kind, FieldKind::Choices { .. });
                        let mut buttons = row().gap_1().flex_wrap();
                        for (value, label) in options {
                            let selected = chosen.contains(&value);
                            let (key, picked) = (field.key.clone(), value.clone());
                            buttons = buttons.child(
                                compact_button(
                                    element_id("form-option", format!("{index}:{value}")),
                                    label,
                                )
                                .debug_selector({
                                    let name = format!("form-option-{}", picked);
                                    move || name
                                })
                                .border_1()
                                .border_color(if selected {
                                    rgb(ACCENT)
                                } else {
                                    quiet_border()
                                })
                                .when(selected, |button| button.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.choose_form_value(
                                            id, serial, &key, &picked, multiple, cx,
                                        )
                                    },
                                )),
                            );
                        }
                        buttons.into_any_element()
                    });
                    if let Some(error) = errors.get(&field.key) {
                        block = block.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(DANGER))
                                .child(error.clone()),
                        );
                    }
                    details = details.child(block);
                }
                let act = |decision| {
                    cx.listener(move |this, _, _, cx| {
                        this.respond_elicitation(id, serial, decision, cx)
                    })
                };
                // A single consequential choice needs a separate, explicit confirmation.
                let picked = action.as_ref().and_then(|key| {
                    let field = form.fields.iter().find(|field| &field.key == key)?;
                    confirm_label(field, held.get(key)?)
                });
                actions = if action.is_some() {
                    match picked {
                        Some(label) => actions.child(
                            compact_button("confirm-choice", format!("Confirm: {label}"))
                                .debug_selector(|| "confirm-choice".into())
                                .bg(rgb(PANEL_HOVER))
                                .on_click(act(Decision::Accept)),
                        ),
                        None => actions.child(
                            compact_button("confirm-choice", "Choose an action")
                                .debug_selector(|| "confirm-choice".into())
                                .text_color(rgb(MUTED)),
                        ),
                    }
                } else {
                    actions.child(
                        compact_button("submit-form", "Submit")
                            .debug_selector(|| "submit-form".into())
                            .bg(rgb(PANEL_HOVER))
                            .on_click(act(Decision::Accept)),
                    )
                };
                actions = actions
                    .child(
                        compact_button("decline-request", "Decline")
                            .debug_selector(|| "elicit-decline".into())
                            .text_color(rgb(MUTED))
                            .on_click(act(Decision::Decline)),
                    )
                    .child(
                        compact_button("dismiss-request", "Dismiss")
                            .debug_selector(|| "elicit-dismiss".into())
                            .text_color(rgb(MUTED))
                            .on_click(act(Decision::Cancel)),
                    );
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

/// The server's name in the app's green, so what it says cannot pass for the app speaking.
fn server_heading(server: &str, asks: &str) -> gpui::Div {
    row()
        .flex_wrap()
        .gap_x_1()
        .child(div().text_color(rgb(ACCENT)).child(server.to_owned()))
        .child(
            div()
                .font_weight(gpui::FontWeight::NORMAL)
                .text_color(rgb(MUTED))
                .child(asks.to_owned()),
        )
}

/// Whether an empty string is an acceptable answer to a text field.
fn accepts_empty(field: &FormField) -> bool {
    matches!(
        field.kind,
        FieldKind::Text {
            min_length: None | Some(0),
            format: None,
            ..
        }
    )
}

/// What the server wrote, as plain text.
fn message_text(message: &str) -> gpui::Div {
    div()
        .text_size(px(14.))
        .line_height(px(22.))
        .child(format!("\u{201c}{message}\u{201d}"))
}

/// The label of the chosen option of a single-choice field.
fn confirm_label(field: &FormField, chosen: &[String]) -> Option<String> {
    let [value] = chosen else {
        return None;
    };
    let FieldKind::Choice(options) = &field.kind else {
        return None;
    };
    options
        .iter()
        .find(|option| &option.value == value)
        .map(|option| option.label.clone())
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
        .aria_label(if expanded { "Hide details" } else { "Details" })
        .debug_selector(|| "approval-details".into())
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(12.))
        .text_color(rgb(MUTED))
        .child(icon(if expanded { "chevron-down" } else { "chevron" }).size(px(12.)))
        .child(if expanded { "Hide details" } else { "Details" })
        .on_click(cx.listener(move |this, _, _, cx| {
            let Some(pending) = this.visible_request(id) else {
                return;
            };
            pending.details = !pending.details;
            if pending.details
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
