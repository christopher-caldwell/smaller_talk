//! Changes made from a phone with chat control. They are already saved; this redraws them
//! without moving focus, opening tabs or touching what is typed on the Mac.
use super::*;
use smaller_talk_application::RemoteEvent;

impl ChatsView {
    pub(crate) fn watch_remote(
        &mut self,
        mut events: mpsc::UnboundedReceiver<RemoteEvent>,
        _: &mut Context<Self>,
    ) {
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            while let Some(event) = events.recv().await {
                if sender.send(UiEvent::Remote(event)).is_err() {
                    break;
                }
            }
        });
    }

    pub(super) fn apply_remote(&mut self, event: RemoteEvent, cx: &mut Context<Self>) {
        match event {
            RemoteEvent::ChatCreated(chat, preferences) => {
                self.add_background_chat(*chat, *preferences);
                self.search_changed(cx);
            }
            RemoteEvent::ChatChanged(chat) => {
                let id = chat.id;
                let archived = chat.archived_at.is_some();
                if let Some(old) = self.chats.iter_mut().find(|c| c.id == id) {
                    *old = *chat;
                }
                if archived {
                    self.close_tab(id, cx);
                }
                self.refresh_project_activity();
                self.search_changed(cx);
                self.management_search_changed(cx);
            }
            RemoteEvent::ChatDeleted(id) => self.apply_event(UiEvent::Deleted(id), cx),
            RemoteEvent::ProjectsChanged(projects) => {
                self.apply_event(UiEvent::Projects(projects), cx)
            }
            RemoteEvent::PreferencesChanged(id, preferences) => {
                if let Some(state) = self.states.get_mut(&id) {
                    state.preferences = (*preferences).clone();
                }
                self.metadata.insert(id, *preferences);
                self.refresh_project_activity();
                self.search_changed(cx);
            }
            RemoteEvent::Resolved(chat, request) => self.request_resolved(chat, &request),
        }
        cx.notify();
    }

    /// Take down a card someone else answered, so it cannot be answered twice.
    pub(super) fn request_resolved(&mut self, chat: Uuid, request: &str) {
        if let Some(state) = self.states.get_mut(&chat)
            && state
                .pending
                .as_ref()
                .is_some_and(|pending| pending.request.id == request)
        {
            state.clear_approval_text();
            state.pending = None;
            if state.activity == Some(Activity::Waiting) {
                state.activity = Some(Activity::Working);
            }
        }
        if let Some(turn) = self.background.get_mut(&chat)
            && turn.pending.as_ref().is_some_and(|p| p.id == request)
        {
            turn.pending = None;
            turn.activity = Some(Activity::Working);
        }
        if let Some(offers) = self.offers.get_mut(&chat) {
            offers.retain(|offer| offer.request.id != request);
            if offers.is_empty() {
                self.offers.remove(&chat);
            }
        }
    }
}
