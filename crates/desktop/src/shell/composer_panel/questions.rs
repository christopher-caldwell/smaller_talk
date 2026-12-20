//! Questions stay above the normal composer. Only this card can send a direct answer.
use super::*;

impl ChatsView {
    pub(in crate::shell) fn pending_question(
        &self,
        chat: Uuid,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let ext = self.extension.as_ref()?;
        let questions: Vec<_> = ext.open_questions(chat).collect();
        let index = questions
            .iter()
            .position(|r| ext.selected(chat) == Some(r.id.as_str()))
            .unwrap_or(0);
        let question = *questions.get(index)?;
        let id = question.id.clone();
        let ask = id.clone();
        let adjacent = self.states.get(&chat)?.question_is_adjacent(ext, &id);
        let expanded = ext.recipient(chat) == Some(id.as_str());
        let mut header = row().w_full().gap_1().child(
            div()
                .id("question-source")
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .text_color(rgb(ACCENT))
                .child(question.author.clone())
                .tooltip(hint(question.author.clone())),
        );
        if questions.len() > 1 {
            let next = questions[(index + 1) % questions.len()].id.clone();
            header = header.child(
                compact_button(
                    "next-question",
                    format!("{}/{} ›", index + 1, questions.len()),
                )
                .aria_label("Next question")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ext) = &mut this.extension {
                        ext.discuss(chat, next.clone());
                        this.focus_composer = true;
                        cx.notify();
                    }
                })),
            );
        }
        header = header
            .child(
                compact_button("ask-about-question", "Ask assistant")
                    .tooltip(hint(
                        "Attach this question to your chat draft without answering it",
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_extension_question_to_draft(chat, &ask, window, cx)
                    })),
            )
            .child(
                compact_button("answer-question", if expanded { "Hide" } else { "Reply" })
                    .debug_selector(|| "question-reply".into())
                    .w(px(56.))
                    .text_color(rgb(ACCENT))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if expanded {
                            this.close_extension_reply(&id, cx)
                        } else {
                            this.open_extension_reply(id.clone(), window, cx)
                        }
                    })),
            );
        let mut card = div()
            .debug_selector(|| "extension-question".into())
            .w_full()
            .max_w(px(800.))
            .min_w(px(0.))
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .border_l_2()
            .border_color(rgb(ACCENT))
            .rounded_md()
            .px_3()
            .py_2()
            .gap_1()
            .child(header)
            .when(!adjacent, |card| {
                card.child(
                    div()
                        .id("pending-question")
                        .text_sm()
                        .line_clamp(3)
                        .child(question.text.clone())
                        .tooltip(hint(question.text.clone())),
                )
            });
        if expanded && let Some(editor) = ext.replies.get(&question.id) {
            let target = question.id.clone();
            let enabled =
                !ext.sending.contains(&target) && !editor.read(cx).text().trim().is_empty();
            let send = compact_button("send-direct-reply", "Send reply")
                .tooltip(hint("Send directly to the requester without using a model"))
                .text_color(rgb(if enabled { ACCENT } else { MUTED }))
                .tab_stop(enabled)
                .when(enabled, |b| {
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        this.send_extension_reply(target.clone(), cx)
                    }))
                });
            card = card.child(
                row()
                    .mt_1()
                    .w_full()
                    .bg(rgb(COMPOSER))
                    .border_1()
                    .rounded_md()
                    .px_2()
                    .py_1()
                    .border_color(if editor.focus_handle(cx).is_focused(window) {
                        rgb(ACCENT)
                    } else {
                        quiet_border()
                    })
                    .child(div().flex_1().min_w(px(0.)).child(editor.clone()))
                    .child(send),
            );
            if let Some(error) = ext.errors.get(&question.id) {
                card = card.child(div().text_sm().text_color(rgb(DANGER)).child(error.clone()));
            }
            if !matches!(ext.connection, ExtensionConnection::Connected) {
                card = card.child(muted(
                    "Offline · Your answer will be delivered on reconnect.",
                ));
            }
        }
        Some(card.into_any_element())
    }
}
