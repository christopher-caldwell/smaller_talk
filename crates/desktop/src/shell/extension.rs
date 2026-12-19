//! The requests a configured local extension sends to its one chat, shown under that chat's
//! transcript. A reply goes only to the question it names, from its own field: never through the
//! composer, its draft or the queue, and never to a model.
use super::*;
use crate::composer::{self, Composer};
use smaller_talk_application::{ExtensionEvent, ExtensionService};
use smaller_talk_domain::{ExtensionConnection, ExtensionRequest, RequestKind, RequestState};

const SHOWN: u32 = 50;

pub(crate) struct ExtensionUi {
    pub service: Arc<ExtensionService>,
    pub requests: Vec<ExtensionRequest>,
    pub connection: ExtensionConnection,
    /// Refreshes started, and the newest one shown. A slower, older read never replaces a newer.
    requested: u64,
    applied: u64,
    /// Open reply fields by request id. Each keeps its own text.
    replies: HashMap<String, Entity<Composer>>,
    errors: HashMap<String, String>,
}

impl ExtensionUi {
    pub fn new(service: Arc<ExtensionService>) -> Self {
        Self {
            service,
            requests: Vec::new(),
            connection: ExtensionConnection::Starting,
            requested: 0,
            applied: 0,
            replies: HashMap::new(),
            errors: HashMap::new(),
        }
    }
}

impl ChatsView {
    pub(super) fn extension_event(&mut self, event: ExtensionEvent) {
        let Some(extension) = &mut self.extension else {
            return;
        };
        match event {
            ExtensionEvent::Connection(connection) => extension.connection = connection,
            ExtensionEvent::Requests(_) => {
                extension.requested += 1;
                let sequence = extension.requested;
                let service = extension.service.clone();
                let sender = self.sender.clone();
                self.services.runtime.spawn(async move {
                    let _ = sender.send(match service.requests(SHOWN).await {
                        Ok(requests) => UiEvent::ExtensionRequests(sequence, requests),
                        Err(error) => UiEvent::StorageError(error.to_string()),
                    });
                });
            }
        }
    }

    pub(super) fn extension_requests(&mut self, sequence: u64, requests: Vec<ExtensionRequest>) {
        let Some(extension) = &mut self.extension else {
            return;
        };
        if sequence <= extension.applied {
            return;
        }
        extension.applied = sequence;
        extension.replies.retain(|id, _| {
            requests
                .iter()
                .any(|r| &r.id == id && r.state() == RequestState::Open)
        });
        extension.requests = requests;
    }

    pub(super) fn extension_replied(&mut self, id: String, result: Result<(), String>) {
        let Some(extension) = &mut self.extension else {
            return;
        };
        match result {
            Ok(()) => {
                extension.replies.remove(&id);
                extension.errors.remove(&id);
            }
            // The text stays in its field so it can be sent again.
            Err(error) => {
                extension.errors.insert(id, error);
            }
        }
    }

    fn open_extension_reply(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(extension) = &mut self.extension else {
            return;
        };
        let editor = extension
            .replies
            .entry(id.clone())
            .or_insert_with(|| {
                let editor = cx.new(Composer::new_single_line);
                editor.update(cx, |editor, _| {
                    editor.set_placeholder("Reply to this question");
                    editor.set_font_size(13.);
                });
                let submit = id.clone();
                cx.subscribe(&editor, move |this, _, _: &composer::Submitted, cx| {
                    this.send_extension_reply(submit.clone(), cx)
                })
                .detach();
                let cancel = id.clone();
                cx.subscribe(&editor, move |this, _, _: &composer::Canceled, cx| {
                    this.close_extension_reply(&cancel, cx)
                })
                .detach();
                cx.subscribe(&editor, |_, _, _: &composer::Changed, cx| cx.notify())
                    .detach();
                editor
            })
            .clone();
        editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn close_extension_reply(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(extension) = &mut self.extension {
            extension.replies.remove(id);
            extension.errors.remove(id);
        }
        self.focus_composer = true;
        cx.notify();
    }

    fn send_extension_reply(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(extension) = &mut self.extension else {
            return;
        };
        let Some(editor) = extension.replies.get(&id) else {
            return;
        };
        let text = editor.read(cx).content();
        extension.errors.remove(&id);
        let service = extension.service.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = service.answer(&id, &text).await.map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::ExtensionReplied(id, result));
        });
        cx.notify();
    }

    /// The cards under the transcript of the extension's chat, or nothing for any other chat.
    pub(crate) fn render_extension_requests(
        &mut self,
        chat: Uuid,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let extension = self.extension.as_ref()?;
        if extension.service.binding().chat != chat || extension.requests.is_empty() {
            return None;
        }
        let offline = match &extension.connection {
            ExtensionConnection::Connected => None,
            ExtensionConnection::Starting => Some("Extension starting…".to_owned()),
            ExtensionConnection::Disconnected => Some(
                "Extension not connected. Replies are saved and sent when it returns.".to_owned(),
            ),
            ExtensionConnection::Stopped(why) => Some(format!(
                "Extension stopped until the app restarts: {why}. Replies are saved."
            )),
        };
        let mut cards = Vec::new();
        for request in extension.requests.clone() {
            let state = request.state();
            let reply = extension.replies.get(&request.id).cloned();
            let error = extension.errors.get(&request.id).cloned();
            let id = request.id.clone();
            let label = if request.kind == RequestKind::Question {
                "Question"
            } else {
                "Update"
            };
            let status = match state {
                RequestState::Event => None,
                RequestState::Open => Some("Waiting for your reply"),
                RequestState::Answered => Some("Sent, waiting for confirmation"),
                RequestState::Resolved => Some("Answered"),
            };
            let mut card = div()
                .id(element_id("extension-request", &request.id))
                .w_full()
                .px_3()
                .py_2()
                .gap_1()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(quiet_border())
                .text_size(px(13.))
                .line_height(px(20.))
                .child(
                    row()
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(ACCENT))
                                .child(format!("{} · {label}", request.author)),
                        )
                        .children(status.map(|status| div().text_color(rgb(MUTED)).child(status))),
                )
                .child(div().child(request.text.clone()));
            if let Some(answer) = &request.answer {
                card = card.child(div().text_color(rgb(MUTED)).child(format!("You: {answer}")));
            }
            if state == RequestState::Open {
                card = match reply {
                    None => {
                        let open = id.clone();
                        card.child(
                            row().child(
                                compact_button(element_id("extension-reply", &id), "Reply")
                                    .aria_label(format!("Reply to {}", request.author))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_extension_reply(open.clone(), window, cx)
                                    })),
                            ),
                        )
                    }
                    Some(editor) => {
                        let send = id.clone();
                        let cancel = id.clone();
                        card.child(
                            row()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(160.))
                                        .px_2()
                                        .rounded_md()
                                        .bg(rgb(COMPOSER))
                                        .child(editor),
                                )
                                .child(
                                    compact_button(element_id("extension-send", &id), "Send")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.send_extension_reply(send.clone(), cx)
                                        })),
                                )
                                .child(
                                    compact_button(element_id("extension-cancel", &id), "Cancel")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.close_extension_reply(&cancel, cx)
                                        })),
                                ),
                        )
                    }
                };
                if let Some(error) = error {
                    card = card.child(div().text_color(rgb(DANGER)).child(error));
                }
            }
            cards.push(card);
        }
        Some(
            div()
                .id("extension-requests")
                .flex_shrink_0()
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(
                    offline.map(|why| div().px_3().py_1().text_size(px(12.)).child(muted(why))),
                )
                .children(cards)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::run_blocks::tests::{Harness, wait};
    use gpui::TestAppContext;
    use smaller_talk_application::ExtensionBinding;
    use smaller_talk_domain::IncomingRequest;

    #[gpui::test]
    fn a_reply_goes_to_its_question_and_leaves_the_draft_and_the_model_alone(
        cx: &mut TestAppContext,
    ) {
        let mut harness = Harness::new();
        let (events, _seen) = mpsc::unbounded_channel();
        let service = Arc::new(ExtensionService::new(
            harness.store.clone(),
            ExtensionBinding {
                id: "test".into(),
                chat: harness.chat,
            },
            events,
        ));
        harness.services.extension = Some(service.clone());
        let (view, cx) = harness.open("Hello", cx);
        let chat = harness.chat;
        let requests = harness.runtime.block_on(async {
            for id in ["q1", "q2"] {
                let question = IncomingRequest::new(id, RequestKind::Question, "Ann", "Which?");
                service.receive(question.unwrap()).await.unwrap();
            }
            service.requests(50).await.unwrap()
        });
        view.update(cx, |v, cx| {
            v.apply_event(UiEvent::ExtensionRequests(1, requests), cx);
            cx.notify();
        });
        view.update_in(cx, |v, window, cx| {
            v.states[&chat]
                .composer
                .update(cx, |c, cx| c.set_content("my draft".into(), window, cx));
            v.open_extension_reply("q2".into(), window, cx);
            let editor = v.extension.as_ref().unwrap().replies["q2"].clone();
            editor.update(cx, |e, cx| e.set_content("blue".into(), window, cx));
            v.send_extension_reply("q2".into(), cx);
        });
        wait(&view, cx, |v| {
            v.extension.as_ref().unwrap().replies.is_empty()
        });

        let states: Vec<_> = harness
            .runtime
            .block_on(service.requests(50))
            .unwrap()
            .iter()
            .map(|r| (r.id.clone(), r.state(), r.answer.clone()))
            .collect();
        assert_eq!(
            states,
            [
                ("q1".to_owned(), RequestState::Open, None),
                (
                    "q2".to_owned(),
                    RequestState::Answered,
                    Some("blue".to_owned())
                ),
            ]
        );
        // The draft is untouched, and nothing was queued or sent to a model.
        assert_eq!(
            view.read_with(cx, |v, cx| v.states[&chat].composer.read(cx).content()),
            "my draft"
        );
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn an_older_refresh_arriving_late_does_not_replace_a_newer_one(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let (events, _seen) = mpsc::unbounded_channel();
        let service = Arc::new(ExtensionService::new(
            harness.store.clone(),
            ExtensionBinding {
                id: "test".into(),
                chat: harness.chat,
            },
            events,
        ));
        harness.services.extension = Some(service.clone());
        let (view, cx) = harness.open("Hello", cx);
        let (older, newer) = harness.runtime.block_on(async {
            let question = |id| IncomingRequest::new(id, RequestKind::Question, "Ann", "Which?");
            service.receive(question("q1").unwrap()).await.unwrap();
            let older = service.requests(50).await.unwrap();
            service.receive(question("q2").unwrap()).await.unwrap();
            (older, service.requests(50).await.unwrap())
        });
        view.update(cx, |v, cx| {
            v.apply_event(UiEvent::ExtensionRequests(2, newer), cx);
            v.apply_event(UiEvent::ExtensionRequests(1, older), cx);
        });
        let shown = view.read_with(cx, |v, _| v.extension.as_ref().unwrap().requests.len());
        assert_eq!(shown, 2);
    }
}
