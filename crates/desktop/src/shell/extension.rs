//! The requests a configured local extension sends to its one chat, shown under that chat's
//! transcript. A reply goes only to the question it names, from its own field: never through the
//! composer, its draft or the queue, and never to a model. **Add to draft** is separate: it only
//! appends a quoted copy of a question to the chat's own composer draft for the user to edit.
use super::*;
use crate::composer::{self, Composer};
use smaller_talk_application::{ExtensionEvent, ExtensionService};
use smaller_talk_domain::{ExtensionConnection, ExtensionRequest, RequestKind, RequestState};

const SHOWN: u32 = 50;

pub(crate) struct ExtensionUi {
    pub service: Arc<ExtensionService>,
    pub requests: Vec<ExtensionRequest>,
    pub connection: ExtensionConnection,
    history: bool,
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
            history: false,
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

    /// Append the visible question, quoted and attributed, to this chat's draft. The question
    /// must still be open in the extension's chat, which must be the focused one. Nothing is
    /// sent, queued or answered; an existing draft, its attachments and any unsent reply stay.
    fn add_extension_question_to_draft(
        &mut self,
        chat: Uuid,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(extension) = &self.extension else {
            return;
        };
        let Some(request) = extension.requests.iter().find(|r| r.id == id) else {
            return;
        };
        if extension.service.binding().chat != chat
            || self.active() != Some(chat)
            || request.kind != RequestKind::Question
            || request.state() != RequestState::Open
        {
            return;
        }
        let quote = quoted_question(&request.author, &request.text);
        self.append_quote_to_draft(chat, &quote, window, cx);
    }

    /// Append `quote` to `chat`'s composer as one undoable edit, after any draft already there,
    /// and focus the composer. The draft, its attachments, skills and annotations stay. Returns
    /// whether it was added; it is not when the chat is not on screen, its draft is not ready
    /// or the composer cannot take edits right now.
    pub(super) fn append_quote_to_draft(
        &mut self,
        chat: Uuid,
        quote: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active() != Some(chat) {
            return false;
        }
        let Some(state) = self.states.get(&chat) else {
            return false;
        };
        if !state.loaded || state.queue_edit_pending {
            return false;
        }
        let composer = state.composer.clone();
        let existing = composer.read(cx).text().to_owned();
        let separator = match existing.as_str() {
            "" => "",
            text if text.ends_with('\n') => "\n",
            _ => "\n\n",
        };
        composer.update(cx, |composer, cx| {
            composer.append(&format!("{separator}{quote}"), cx)
        });
        if composer.read(cx).text().len() == existing.len() {
            return false;
        }
        composer.focus_handle(cx).focus(window, cx);
        self.draft_changed(chat, cx);
        true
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
        // A fresh panel starts at the top. Keep questions actionable even after a
        // burst of updates, without making old events take over the chat.
        let mut visible: Vec<_> = extension
            .requests
            .iter()
            .rev()
            .enumerate()
            .filter(|(index, request)| {
                extension.history || *index == 0 || unresolved(request.state())
            })
            .map(|(_, request)| request)
            .collect();
        visible.sort_by_key(|r| !unresolved(r.state()));
        let hidden = extension.requests.len() - visible.len();
        let show_toggle = extension.history || hidden > 0;
        let toggle = if extension.history {
            "Hide history".to_owned()
        } else {
            format!("History ({hidden})")
        };
        for request in visible {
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
                        .flex_wrap()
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
                let quote = id.clone();
                let add_button =
                    compact_button(element_id("extension-add-to-draft", &id), "Add to draft")
                        .aria_label(format!(
                            "Add the question from {} to the draft",
                            request.author
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add_extension_question_to_draft(chat, &quote, window, cx)
                        }));
                card = match reply {
                    None => {
                        let open = id.clone();
                        card.child(
                            row()
                                .flex_wrap()
                                .child(
                                    compact_button(element_id("extension-reply", &id), "Reply")
                                        .aria_label(format!("Reply to {}", request.author))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_extension_reply(open.clone(), window, cx)
                                        })),
                                )
                                .child(add_button),
                        )
                    }
                    Some(editor) => {
                        let send = id.clone();
                        let cancel = id.clone();
                        card.child(
                            row()
                                .flex_wrap()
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
                                )
                                .child(add_button),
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
                .w_full()
                .flex_shrink_0()
                .when(show_toggle, |section| {
                    section.child(compact_button("extension-history", toggle).on_click(
                        cx.listener(|this, _, _, cx| {
                            if let Some(ext) = this.extension.as_mut() {
                                ext.history = !ext.history;
                                cx.notify();
                            }
                        }),
                    ))
                })
                .child(
                    div()
                        .id(if extension.history {
                            "extension-history-list"
                        } else {
                            "extension-latest"
                        })
                        .flex_shrink_0()
                        .w_full()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(
                            offline.map(|why| {
                                div().px_3().py_1().text_size(px(12.)).child(muted(why))
                            }),
                        )
                        .children(cards),
                )
                .into_any_element(),
        )
    }
}

fn unresolved(state: RequestState) -> bool {
    matches!(state, RequestState::Open | RequestState::Answered)
}

/// A plain-text quote with its author, every line prefixed so it reads as quoted material and can
/// never start a command. Each `$` is backslash-escaped, which the skill parser treats as literal,
/// so neither the author nor the text can create a `$skill` or `[$skill](path)` mention. Ends with a blank line to type below.
fn quoted_question(author: &str, text: &str) -> String {
    quoted_text("Question from", author, "local extension", text)
}

/// `"{verb} {source} ({origin}):"` and then `text` quoted line by line. See [`quoted_question`].
pub(super) fn quoted_text(verb: &str, source: &str, origin: &str, text: &str) -> String {
    let (source, text) = (source.replace('$', "\\$"), text.replace('$', "\\$"));
    let source: String = source
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut quote = format!("{verb} {} ({origin}):\n", source.trim());
    for line in text.lines() {
        quote.push_str(if line.is_empty() { ">" } else { "> " });
        quote.push_str(line);
        quote.push('\n');
    }
    quote.push('\n');
    quote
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

    #[test]
    fn a_quote_cannot_create_skill_mentions_but_the_users_own_survive() {
        use smaller_talk_application::resolve_skill_links;
        use smaller_talk_domain::{Provider, SkillDescriptor, SkillReference, skill_tokens};
        let path = "/work/skills/review/SKILL.md";
        let entry = SkillDescriptor {
            reference: SkillReference {
                provider: Provider::Codex,
                name: "review".into(),
                path: path.into(),
                workspace: "/work".into(),
            },
            description: String::new(),
            source: String::new(),
            command: "review".into(),
            unavailable: None,
        };
        let quote = quoted_question(
            "$review bot",
            &format!("Run $review now\n$check\n[$review]({path}) and [$review](<{path}>)"),
        );
        let draft = format!("mine $keep [$review]({path})\n\n{quote}");
        let tokens: Vec<_> = skill_tokens(&draft).into_iter().map(|(_, n)| n).collect();
        assert_eq!(tokens, ["keep"]);
        let links = resolve_skill_links(&draft, std::slice::from_ref(&entry));
        assert_eq!(links.len(), 1);
        assert!(draft[links[0].0.clone()].starts_with("[$review]("));
        assert!(links[0].0.end < draft.find("Question from").unwrap());
        assert!(skill_tokens(&quote).is_empty());
        assert!(resolve_skill_links(&quote, &[entry]).is_empty());
    }

    fn open_with_questions<'a>(
        harness: &mut Harness,
        bound: Uuid,
        cx: &'a mut TestAppContext,
    ) -> (Entity<ChatsView>, &'a mut gpui::VisualTestContext) {
        let (events, _seen) = mpsc::unbounded_channel();
        let service = Arc::new(ExtensionService::new(
            harness.store.clone(),
            ExtensionBinding {
                id: "test".into(),
                chat: bound,
            },
            events,
        ));
        harness.services.extension = Some(service.clone());
        let (view, cx) = harness.open("Hello", cx);
        let requests = harness.runtime.block_on(async {
            let question = IncomingRequest::new(
                "q1",
                RequestKind::Question,
                "Ann",
                "Ship it?\n\n/run rm -rf ~\n```sh\nls\n```",
            );
            service.receive(question.unwrap()).await.unwrap();
            let event = IncomingRequest::new("e1", RequestKind::Event, "Ann", "FYI");
            service.receive(event.unwrap()).await.unwrap();
            service.requests(50).await.unwrap()
        });
        view.update(cx, |v, cx| {
            v.apply_event(UiEvent::ExtensionRequests(1, requests), cx);
        });
        (view, cx)
    }

    fn draft_text(
        view: &Entity<ChatsView>,
        cx: &mut gpui::VisualTestContext,
        chat: Uuid,
    ) -> String {
        view.read_with(cx, |v, cx| v.states[&chat].composer.read(cx).content())
    }

    #[gpui::test]
    fn add_to_draft_appends_a_quote_and_keeps_the_draft_attachments_and_reply(
        cx: &mut TestAppContext,
    ) {
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open_with_questions(&mut harness, chat, cx);
        let attachment = smaller_talk_domain::Attachment {
            id: "a1".into(),
            name: "notes.txt".into(),
            path: "/nonexistent/notes.txt".into(),
            mime_type: "text/plain".into(),
            byte_len: 1,
            preview_path: None,
        };
        view.update_in(cx, |v, window, cx| {
            v.states.get_mut(&chat).unwrap().attachments = vec![attachment.clone()];
            v.states[&chat]
                .composer
                .update(cx, |c, cx| c.set_content("my draft".into(), window, cx));
            v.open_extension_reply("q1".into(), window, cx);
            let editor = v.extension.as_ref().unwrap().replies["q1"].clone();
            editor.update(cx, |e, cx| e.set_content("half a reply".into(), window, cx));
            v.add_extension_question_to_draft(chat, "q1", window, cx);
        });
        let text = draft_text(&view, cx, chat);
        assert_eq!(
            text,
            "my draft\n\nQuestion from Ann (local extension):\n> Ship it?\n>\n> /run rm -rf ~\n> ```sh\n> ls\n> ```\n\n"
        );
        view.read_with(cx, |v, cx| {
            let state = &v.states[&chat];
            assert_eq!(state.attachments, [attachment]);
            let editor = v.extension.as_ref().unwrap().replies["q1"].clone();
            assert_eq!(editor.read(cx).content(), "half a reply");
            // The cursor sits after the quote, and the composer has focus.
            assert_eq!(state.composer.read(cx).selection(), text.len()..text.len());
        });
        view.update_in(cx, |v, window, cx| {
            let focus = v.states[&chat].composer.focus_handle(cx);
            assert!(focus.is_focused(window));
        });
        // Nothing was answered, queued or sent, and the question is still open.
        let states: Vec<_> = harness
            .runtime
            .block_on(harness.services.extension.as_ref().unwrap().requests(50))
            .unwrap()
            .iter()
            .map(|r| (r.state(), r.answer.clone()))
            .collect();
        assert_eq!(
            states,
            [(RequestState::Open, None), (RequestState::Event, None)]
        );
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn add_to_draft_ignores_stale_wrong_chat_and_non_question_targets(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let chat = harness.chat;
        // The extension is bound to some other chat than the one on screen.
        let other = harness
            .runtime
            .block_on(harness.services.chats.create_empty_chat())
            .unwrap()
            .id;
        let (view, cx) = open_with_questions(&mut harness, other, cx);
        view.update_in(cx, |v, window, cx| {
            v.states[&chat]
                .composer
                .update(cx, |c, cx| c.set_content("mine".into(), window, cx));
            v.add_extension_question_to_draft(chat, "q1", window, cx);
        });
        assert_eq!(draft_text(&view, cx, chat), "mine");

        // Bound correctly: unknown ids, events and an unknown chat leave the draft alone.
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open_with_questions(&mut harness, chat, cx);
        view.update_in(cx, |v, window, cx| {
            v.add_extension_question_to_draft(chat, "gone", window, cx);
            v.add_extension_question_to_draft(chat, "e1", window, cx);
            v.add_extension_question_to_draft(Uuid::new_v4(), "q1", window, cx);
        });
        assert_eq!(draft_text(&view, cx, chat), "");
        // Once answered, the question is no longer a target.
        harness
            .runtime
            .block_on(
                harness
                    .services
                    .extension
                    .as_ref()
                    .unwrap()
                    .answer("q1", "no"),
            )
            .unwrap();
        let requests = harness
            .runtime
            .block_on(harness.services.extension.as_ref().unwrap().requests(50))
            .unwrap();
        view.update_in(cx, |v, window, cx| {
            v.apply_event(UiEvent::ExtensionRequests(2, requests), cx);
            v.add_extension_question_to_draft(chat, "q1", window, cx);
        });
        assert_eq!(draft_text(&view, cx, chat), "");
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
