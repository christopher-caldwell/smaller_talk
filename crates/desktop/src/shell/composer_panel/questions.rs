//! Extension-only controls inside the shared composer frame.
use super::*;

impl ChatsView {
    /// Keep the human decision within reach while the rest of the conversation scrolls.
    pub(super) fn pending_question(
        &self,
        chat: Uuid,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let ext = self.extension.as_ref()?;
        let questions: Vec<_> = ext.open_questions(chat).collect();
        if questions.is_empty() {
            return None;
        }
        let index = questions
            .iter()
            .position(|r| ext.selected(chat) == Some(r.id.as_str()))
            .unwrap_or(0);
        let question = questions[index];
        let target = question.id.clone();
        let ask = target.clone();
        let direct = ext.recipient(chat).is_some();
        let mut controls = row().w_full().flex_wrap().gap_1();
        if !direct {
            controls = controls.child(
                compact_button("answer-question", "Reply directly")
                    .text_color(rgb(ACCENT))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_extension_reply(target.clone(), window, cx)
                    })),
            );
        }
        let attached = self.states[&chat].panel_context.iter().any(|item| {
            item.title == "Pending question"
                && item.source == question.author
                && item.text.ends_with(&question.text)
        });
        if !attached {
            controls = controls.child(
                compact_button("ask-about-question", "Ask my assistant")
                    .tooltip(hint(
                        "Attach the question to your assistant draft. Nothing is sent.",
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_extension_question_to_draft(chat, &ask, window, cx)
                    })),
            );
        }
        if questions.len() > 1 {
            let next = questions[(index + 1) % questions.len()].id.clone();
            controls = controls.child(
                compact_button(
                    "next-question",
                    format!("Next ({}/{})", index + 1, questions.len()),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if direct {
                        this.open_extension_reply(next.clone(), window, cx);
                    } else if let Some(ext) = &mut this.extension {
                        ext.discuss(chat, next.clone());
                        cx.notify();
                    }
                })),
            );
        }
        Some(
            div()
                .w_full()
                .border_b_1()
                .border_color(rgb(BORDER))
                .pb_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(rgb(ATTENTION))
                        .child(format!("Waiting for you · {}", question.author)),
                )
                .child(
                    div()
                        .id("pending-question")
                        .text_sm()
                        .line_clamp(2)
                        .child(question.text.clone())
                        .tooltip(hint(question.text.clone())),
                )
                .child(controls)
                .into_any_element(),
        )
    }

    pub(super) fn direct_reply(
        &self,
        mut composer: gpui::Stateful<gpui::Div>,
        input: Entity<Composer>,
        ext: &extension::ExtensionUi,
        request: &ExtensionRequest,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let enabled =
            !ext.sending.contains(&request.id) && !input.read(cx).text().trim().is_empty();
        let send = send_button("send-direct-reply", enabled, false)
            .tooltip(hint("Send this answer directly without a model"))
            .when(enabled, |button| {
                let id = request.id.clone();
                button.on_click(
                    cx.listener(move |this, _, _, cx| this.send_extension_reply(id.clone(), cx)),
                )
            });
        let target = request.id.clone();
        let mut controls = row()
            .w_full()
            .gap_1()
            .child(
                div()
                    .id("reply-target")
                    .min_w(px(0.))
                    .flex_1()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(ACCENT))
                    .child(format!("Reply to {}", request.author))
                    .tooltip(hint(request.text.clone())),
            )
            .child(
                compact_button("return-to-model", "My assistant")
                    .tooltip(hint(
                        "Return to your model draft. Your unsent reply stays here.",
                    ))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.close_extension_reply(&target, cx)),
                    ),
            );
        controls = controls.child(send);
        if let Some(error) = ext.errors.get(&request.id) {
            composer = composer.child(div().text_sm().text_color(rgb(DANGER)).child(error.clone()));
        }
        if !matches!(ext.connection, ExtensionConnection::Connected) {
            composer = composer.child(muted(
                "Offline · Your answer will be delivered on reconnect.",
            ));
        }
        composer.child(input).child(controls).into_any_element()
    }
}
