//! Project local requests into the native chat timeline. Provider context is handled separately at turn start.
//! The composer keeps one independent text buffer for each explicitly addressed reply.
use super::*;
use crate::composer::{self, Composer};
use smaller_talk_application::{ExtensionEvent, ExtensionService};
use smaller_talk_domain::{ExtensionConnection, ExtensionRequest, RequestKind, RequestState};

const SHOWN: u32 = smaller_talk_domain::MAX_KEPT_REQUESTS as u32;

/// A pinned question can expand its own editor without changing the chat composer.
struct QuestionSelection {
    id: String,
    direct: bool,
}

pub(crate) struct ExtensionUi {
    pub service: Arc<ExtensionService>,
    pub requests: Vec<ExtensionRequest>,
    pub connection: ExtensionConnection,
    selection: HashMap<Uuid, QuestionSelection>,
    pub(super) sending: HashSet<String>,
    /// Refreshes started, and the newest one shown. A slower, older read never replaces a newer.
    requested: u64,
    applied: u64,
    /// Open reply fields by request id. Each keeps its own text.
    pub(super) replies: HashMap<String, Entity<Composer>>,
    pub(super) errors: HashMap<String, String>,
}

impl ExtensionUi {
    pub(crate) fn open_questions(&self, chat: Uuid) -> impl Iterator<Item = &ExtensionRequest> {
        self.requests
            .iter()
            .filter(move |r| r.chat == chat && r.state() == RequestState::Open)
    }

    pub(super) fn selected(&self, chat: Uuid) -> Option<&str> {
        self.selection.get(&chat).map(|s| s.id.as_str())
    }

    pub(super) fn recipient(&self, chat: Uuid) -> Option<&str> {
        self.selection
            .get(&chat)
            .filter(|s| s.direct)
            .map(|s| s.id.as_str())
    }

    pub(super) fn discuss(&mut self, chat: Uuid, id: String) {
        self.selection
            .insert(chat, QuestionSelection { id, direct: false });
    }

    fn collapse_reply(&mut self, chat: Uuid) {
        if let Some(selection) = self.selection.get_mut(&chat) {
            selection.direct = false;
        }
    }

    pub fn new(service: Arc<ExtensionService>) -> Self {
        Self {
            service,
            requests: Vec::new(),
            connection: ExtensionConnection::Starting,
            selection: HashMap::new(),
            sending: HashSet::new(),
            requested: 0,
            applied: 0,
            replies: HashMap::new(),
            errors: HashMap::new(),
        }
    }
}

pub(crate) struct TimelineEntry {
    pub row: usize,
    pub request: usize,
    pub inactive: bool,
    pub answer: bool,
}

impl ChatViewState {
    // List positions include extension rows. Model-specific operations keep their existing
    // message indices so a local reply can never become a turn, retry or command.
    pub(super) fn reset_timeline(
        &mut self,
        chat: Uuid,
        extension: Option<&ExtensionUi>,
        history: &[ExtensionRequest],
    ) {
        self.extension_rows.clear();
        let mut times = Vec::new();
        let live = extension.map_or(&[][..], |ext| ext.requests.as_slice());
        for (inactive, rows) in [(false, live), (true, history)] {
            for (index, req) in rows.iter().enumerate().filter(|(_, r)| r.chat == chat) {
                times.push((req.received_at, index, false, inactive));
                if let Some(at) = req.answered_at {
                    times.push((at, index, true, inactive));
                }
            }
        }
        times.sort_by_key(|t| t.0);
        for (at, request, answer, inactive) in times {
            let row =
                self.messages.partition_point(|m| m.created_at <= at) + self.extension_rows.len();
            self.extension_rows.push(TimelineEntry {
                row,
                request,
                answer,
                inactive,
            });
        }
        let top = self.list.logical_scroll_top();
        self.list
            .reset(self.messages.len() + self.extension_rows.len());
        if self.follow {
            self.list.scroll_to_end();
        } else if top.item_ix < self.list.item_count() {
            self.list.scroll_to(top);
        }
    }

    // At the bottom, the final transcript row sits directly above the reply controls.
    pub(super) fn question_is_adjacent(&self, ext: &ExtensionUi, id: &str) -> bool {
        self.follow
            && self.extension_rows.last().is_some_and(|entry| {
                !entry.inactive
                    && !entry.answer
                    && entry.row + 1 == self.list.item_count()
                    && ext
                        .requests
                        .get(entry.request)
                        .is_some_and(|row| row.id == id)
            })
    }

    pub(super) fn transcript_index(&self, index: usize) -> usize {
        let mut row = index;
        for entry in &self.extension_rows {
            if entry.row > row {
                break;
            }
            row += 1;
        }
        row
    }

    pub(crate) fn remeasure_message(&self, index: usize) {
        let row = self.transcript_index(index);
        self.list.remeasure_items(row..row + 1);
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
                let chats = self.services.chats.clone();
                let workspace = self.services.workspace.clone();
                let known: HashSet<_> = self.chats.iter().map(|c| c.id).collect();
                self.services.runtime.spawn(async move {
                    let _ = sender.send(match service.requests(SHOWN).await {
                        Ok(requests) => {
                            let missing: HashSet<_> = requests
                                .iter()
                                .map(|r| r.chat)
                                .filter(|id| !known.contains(id))
                                .collect();
                            for id in missing {
                                if let Ok(Some(chat)) = chats.find_chat(id).await
                                    && let Ok(prefs) = workspace.preferences(id).await
                                {
                                    let _ = sender.send(UiEvent::ExtensionChat(chat, prefs));
                                }
                            }
                            UiEvent::ExtensionRequests(sequence, requests)
                        }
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
        let active = self.panes.active();
        extension.selection.retain(|chat, selection| {
            let keep = requests.iter().any(|r| {
                r.chat == *chat && r.id == selection.id && r.state() == RequestState::Open
            });
            if !keep && selection.direct && Some(*chat) == active {
                self.focus_composer = true;
            }
            keep
        });
        // Indices into this snapshot may change for any conversation after pruning.
        let affected: HashSet<_> = extension
            .requests
            .iter()
            .chain(&requests)
            .map(|r| r.chat)
            .collect();
        extension.requests = requests;
        for chat in affected {
            if let Some(state) = self.states.get_mut(&chat) {
                state.reset_timeline(chat, Some(extension), &self.inactive_history);
            }
        }
    }

    pub(super) fn extension_replied(
        &mut self,
        id: String,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        let Some(extension) = &mut self.extension else {
            return;
        };
        extension.sending.remove(&id);
        match result {
            Ok(()) => {
                if self
                    .panes
                    .active()
                    .is_some_and(|chat| extension.recipient(chat) == Some(id.as_str()))
                {
                    self.focus_composer = true;
                }
                extension
                    .selection
                    .retain(|_, selection| selection.id != id);
                extension.replies.remove(&id);
                extension.errors.remove(&id);
            }
            // The text stays in its field so it can be sent again.
            Err(error) => {
                if let Some(editor) = extension.replies.get(&id) {
                    editor.update(cx, |input, cx| input.set_editable(true, cx));
                }
                extension.errors.insert(id, error);
            }
        }
    }

    pub(crate) fn open_extension_reply(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active();
        let Some(extension) = &mut self.extension else {
            return;
        };
        let Some(chat) = active else { return };
        if !extension.open_questions(chat).any(|r| r.id == id) {
            return;
        }
        extension.selection.insert(
            chat,
            QuestionSelection {
                id: id.clone(),
                direct: true,
            },
        );
        self.popup = None;
        self.focus_composer = false;
        let editor = extension
            .replies
            .entry(id.clone())
            .or_insert_with(|| {
                let editor = cx.new(Composer::new);
                editor.update(cx, |editor, cx| {
                    editor.set_placeholder("Write a direct reply…");
                    editor.set_max_rows(3, cx);
                    editor.set_font_size(15.);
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

    /// Attach the visible question to this chat’s normal model draft. The question
    /// must still be open in the extension's chat, which must be the focused one. Nothing is
    /// sent, queued or answered; an existing draft, its attachments and any unsent reply stay.
    pub(crate) fn add_extension_question_to_draft(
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
        if request.chat != chat
            || self.active() != Some(chat)
            || request.kind != RequestKind::Question
            || request.state() != RequestState::Open
        {
            return;
        }
        let author = request.author.clone();
        let context = format!(
            "Question from {author} to the user, awaiting their decision:\n{}",
            request.text
        );
        if self.attach_draft_context(chat, author, "Pending question".into(), context, cx) {
            if let Some(ext) = &mut self.extension {
                ext.discuss(chat, id.to_string());
            }
            if self.states[&chat].composer.read(cx).text().is_empty() {
                self.append_quote_to_draft(chat, "What is this asking me to decide?", window, cx);
            }
            self.states[&chat]
                .composer
                .focus_handle(cx)
                .focus(window, cx);
        }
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
        if self.panes.pane_of(chat).is_none() {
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
        if self.active() == Some(chat) {
            composer.focus_handle(cx).focus(window, cx);
        }
        self.draft_changed(chat, cx);
        true
    }

    pub(super) fn close_extension_reply(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(extension) = &mut self.extension {
            if let Some(chat) = self
                .panes
                .active()
                .filter(|chat| extension.recipient(*chat) == Some(id))
            {
                extension.collapse_reply(chat);
            }
            extension.errors.remove(id);
        }
        self.focus_composer = true;
        cx.notify();
    }

    pub(super) fn send_extension_reply(&mut self, id: String, cx: &mut Context<Self>) {
        let active = self.active();
        let Some(extension) = &mut self.extension else {
            return;
        };
        let Some(chat) = active else { return };
        let Some(editor) = extension.replies.get(&id) else {
            return;
        };
        let text = editor.read(cx).content();
        if extension.recipient(chat) != Some(id.as_str())
            || text.trim().is_empty()
            || !extension.open_questions(chat).any(|r| r.id == id)
            || !extension.sending.insert(id.clone())
        {
            return;
        }
        editor.update(cx, |input, cx| input.set_editable(false, cx));
        extension.errors.remove(&id);
        let service = extension.service.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = service.answer(&id, &text).await.map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::ExtensionReplied(id, result));
        });
        cx.notify();
    }
}

/// A plain-text quote with its author, every line prefixed so it reads as quoted material and can
/// never start a command. Each `$` is backslash-escaped, which the skill parser treats as literal,
/// so neither the author nor the text can create a `$skill` or `[$skill](path)` mention. Ends with a blank line to type below.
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
            assert_eq!(v.extension.as_ref().unwrap().recipient(chat), None);
            v.open_extension_reply("q2".into(), window, cx);
            let editor = v.extension.as_ref().unwrap().replies["q2"].clone();

            assert_ne!(v.states[&chat].composer, editor);
            assert_eq!(v.states[&chat].composer.read(cx).text(), "my draft");
            v.send_extension_reply("q1".into(), cx);
        });
        cx.simulate_input("blue");
        cx.simulate_keystrokes("enter");
        wait(&view, cx, |v| {
            v.extension.as_ref().unwrap().replies.is_empty()
        });

        let restored = harness.runtime.block_on(service.requests(50)).unwrap();
        view.update(cx, |v, cx| {
            v.apply_event(UiEvent::ExtensionRequests(2, restored), cx);
            let state = &v.states[&chat];
            assert_eq!(state.list.item_count(), state.messages.len() + 3);
            assert!(state.extension_rows.last().unwrap().answer);
            let ext = v.extension.as_ref().unwrap();
            assert_eq!(ext.selected(chat), None);
            assert_eq!(ext.recipient(chat), None);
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
        let quote = quoted_text(
            "Text from",
            "$review bot",
            "local panel",
            &format!("Run $review now\n$check\n[$review]({path}) and [$review](<{path}>)"),
        );
        let draft = format!("mine $keep [$review]({path})\n\n{quote}");
        let tokens: Vec<_> = skill_tokens(&draft).into_iter().map(|(_, n)| n).collect();
        assert_eq!(tokens, ["keep"]);
        let links = resolve_skill_links(&draft, std::slice::from_ref(&entry));
        assert_eq!(links.len(), 1);
        assert!(draft[links[0].0.clone()].starts_with("[$review]("));
        assert!(links[0].0.end < draft.find("Text from").unwrap());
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
    fn only_collapse_the_pin_when_its_question_is_the_last_visible_row(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open_with_questions(&mut harness, chat, cx);
        view.update(cx, |v, _| {
            let ext = v.extension.as_mut().unwrap();
            let state = v.states.get_mut(&chat).unwrap();
            state.follow = true;
            ext.requests[0].received_at = chrono::Utc::now() + chrono::Duration::seconds(10);
            state.reset_timeline(chat, Some(ext), &[]);
            assert!(state.question_is_adjacent(ext, "q1"));
            assert!(!state.question_is_adjacent(ext, "other"));
            state.follow = false;
            assert!(!state.question_is_adjacent(ext, "q1"));
            state.follow = true;
            ext.requests[1].received_at =
                ext.requests[0].received_at + chrono::Duration::seconds(1);
            state.reset_timeline(chat, Some(ext), &[]);
            assert!(!state.question_is_adjacent(ext, "q1"));
        });
    }

    #[gpui::test]
    fn local_messages_interleave_without_changing_provider_turns(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open_with_questions(&mut harness, chat, cx);
        view.update(cx, |v, cx| {
            let mut requests = v.extension.as_ref().unwrap().requests.clone();
            let at = requests[0].received_at;
            let user = Message {
                id: Uuid::new_v4(),
                chat_id: chat,
                role: MessageRole::User,
                body: "Help me decide".into(),
                created_at: at + chrono::Duration::seconds(1),
            };
            let mut model = user.clone();
            model.id = Uuid::new_v4();
            model.role = MessageRole::Assistant;
            model.created_at = at + chrono::Duration::seconds(2);
            v.states.get_mut(&chat).unwrap().messages = vec![user, model];
            requests[0].answer = Some("staging".into());
            requests[0].answered_at = Some(at + chrono::Duration::seconds(3));
            requests[1].received_at = at + chrono::Duration::seconds(4);
            v.apply_event(UiEvent::ExtensionRequests(2, requests), cx);
            let state = &v.states[&chat];
            assert_eq!(state.messages.len(), 2);
            assert_eq!(state.list.item_count(), 5);
            assert_eq!(state.transcript_index(0), 1);
            assert_eq!(state.transcript_index(1), 2);
            assert_eq!(
                state
                    .extension_rows
                    .iter()
                    .map(|e| (e.row, e.answer))
                    .collect::<Vec<_>>(),
                [(0, false), (3, true), (4, false)]
            );
        });
    }

    #[gpui::test]
    fn opening_a_question_never_moves_or_retargets_the_assistant(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open_with_questions(&mut harness, chat, cx);
        for width in [940., 390.] {
            cx.simulate_resize(gpui::size(px(width), px(760.)));
            cx.run_until_parked();
            let bounds = cx.debug_bounds("assistant-composer").unwrap();
            super::super::run_blocks::tests::click("question-reply", cx);
            assert_eq!(cx.debug_bounds("assistant-composer"), Some(bounds));
            let question = cx.debug_bounds("extension-question").unwrap();
            assert!(question.bottom() <= bounds.top());
            assert!(question.contains(&cx.debug_bounds("question-reply").unwrap().center()));
            view.update_in(cx, |v, window, cx| {
                let ext = v.extension.as_ref().unwrap();
                assert_eq!(ext.recipient(chat), Some("q1"));
                assert!(ext.replies["q1"].focus_handle(cx).is_focused(window));
            });
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            view.read_with(cx, |v, _| {
                assert_eq!(v.extension.as_ref().unwrap().recipient(chat), None)
            });
        }
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn sending_from_chat_does_not_submit_the_expanded_reply(cx: &mut TestAppContext) {
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open_with_questions(&mut harness, chat, cx);
        view.update_in(cx, |v, window, cx| {
            let settings = &mut v.states.get_mut(&chat).unwrap().preferences.execution;
            settings.model = Some("fixture".into());
            v.provider_status
                .insert(settings.provider, ProviderReadiness::Ready);
            v.open_extension_reply("q1".into(), window, cx);
        });
        cx.simulate_input("staging");
        view.update_in(cx, |v, window, cx| {
            v.states[&chat].composer.focus_handle(cx).focus(window, cx);
        });
        cx.simulate_input("What does this mean?");
        cx.simulate_keystrokes("enter");
        wait(&view, cx, |v| {
            !v.states[&chat].enqueue_pending && !harness.sent().is_empty()
        });
        assert_eq!(harness.sent(), ["What does this mean?"]);
        view.read_with(cx, |v, cx| {
            let ext = v.extension.as_ref().unwrap();
            assert_eq!(ext.replies["q1"].read(cx).text(), "staging");
            assert!(ext.sending.is_empty());
        });
        let requests = harness
            .runtime
            .block_on(harness.services.extension.as_ref().unwrap().requests(50))
            .unwrap();
        assert_eq!(
            requests.iter().find(|q| q.id == "q1").unwrap().state(),
            RequestState::Open
        );
    }

    #[gpui::test]
    fn discuss_attaches_context_and_keeps_the_draft_attachments_and_reply(cx: &mut TestAppContext) {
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
        assert_eq!(text, "my draft");
        view.read_with(cx, |v, cx| {
            let state = &v.states[&chat];
            assert_eq!(state.panel_context.len(), 1);
            assert!(
                state.panel_context[0]
                    .text
                    .contains("awaiting their decision:\nShip it?")
            );
            let ext = v.extension.as_ref().unwrap();
            assert_eq!(ext.selected(chat), Some("q1"));
            assert_eq!(ext.recipient(chat), None);
            assert_eq!(state.attachments, [attachment]);
            let editor = v.extension.as_ref().unwrap().replies["q1"].clone();
            assert_eq!(editor.read(cx).content(), "half a reply");
            // The original model text and cursor remain in place.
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
