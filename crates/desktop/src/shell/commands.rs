use super::*;

/// Whether the desktop's copy of chat `id` has no stored session for `provider`.
fn lacks_provider_session(chats: &[Chat], id: Uuid, provider: Provider) -> bool {
    chats.iter().find(|c| c.id == id).is_none_or(|c| {
        c.binding
            .as_ref()
            .is_none_or(|b| b.adapter_key != provider.key())
    })
}

/// Copy the binding a finished turn stored into the desktop's chat list.
///
/// Only the binding is replaced: title and archive state have their own events,
/// and this reload may race with them.
pub(super) fn refresh_binding(chats: &mut [Chat], id: Uuid, binding: Option<ExecutionBinding>) {
    if let Some(chat) = chats.iter_mut().find(|c| c.id == id) {
        chat.binding = binding;
    }
}

impl ChatsView {
    pub(super) fn compaction_unavailable(&self, id: Uuid) -> Option<&'static str> {
        let Some(state) = self.states.get(&id) else {
            return Some("Load a conversation first");
        };
        if self.is_new_chat(id)
            || state.preferences.new_session
            || lacks_provider_session(&self.chats, id, state.preferences.execution.provider)
        {
            return Some("Send a normal message first to establish the current provider session");
        }
        if !self
            .app_settings
            .provider(state.preferences.execution.provider)
            .enabled
            || !matches!(
                self.provider_status
                    .get(&state.preferences.execution.provider),
                Some(ProviderReadiness::Ready)
            )
        {
            return Some("Enable this provider and check sign-in in Settings");
        }
        if !self.archive_eligible(id) {
            return Some("Wait until the chat is idle and its queue is empty");
        }
        None
    }

    pub(super) fn update_command_picker(&mut self, id: Uuid, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.states.get(&id) else {
            return false;
        };
        if state.composer.read(cx).composing() {
            return false;
        }
        let text = state.composer.read(cx).text();
        let trimmed = text.trim_start();
        let query = trimmed.strip_prefix('/').filter(|s| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        });
        if let Some(query) = query {
            if self
                .command_dismissed
                .as_ref()
                .is_none_or(|(chat, dismissed)| *chat != id || dismissed != text)
            {
                self.popup = Some(Popup::Commands);
                self.command_query = query.into();
                self.popup_index = 0;
                self.states[&id]
                    .composer
                    .update(cx, |e, _| e.set_picker_navigation(true));
            }
            self.draft_changed(id, cx);
            cx.notify();
            return true;
        }
        if matches!(self.popup, Some(Popup::Commands)) {
            self.popup = None;
            self.states[&id]
                .composer
                .update(cx, |e, _| e.set_picker_navigation(false));
        }
        false
    }
    pub(super) fn accept_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active() else {
            return;
        };
        self.command_dismissed = Some((id, "/compact".into()));
        self.states[&id].composer.update(cx, |e, cx| {
            e.set_content("/compact".into(), window, cx);
            e.set_picker_navigation(false);
        });
        self.dismiss_popup(window, cx);
        self.draft_changed(id, cx);
    }
    pub(super) fn try_command(&mut self, id: Uuid, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.states.get(&id) else {
            return true;
        };
        let draft = state.composer.read(cx).draft(state.attachments.clone());
        let error = match composer_command(&draft.text) {
            ComposerCommand::Message => return false,
            ComposerCommand::Invalid(reason) => Some(reason),
            ComposerCommand::Compact
                if !draft.attachments.is_empty() || !draft.skills.is_empty() =>
            {
                Some("Use /compact alone, without attachments or skills.".into())
            }
            ComposerCommand::Compact
                if self.is_new_chat(id)
                    || state.preferences.new_session
                    || lacks_provider_session(
                        &self.chats,
                        id,
                        state.preferences.execution.provider,
                    ) =>
            {
                Some(
                    "Send a normal message first to establish the current provider session.".into(),
                )
            }
            ComposerCommand::Compact if !self.archive_eligible(id) => Some(
                "Wait until this chat is idle and its queue is empty before compacting.".into(),
            ),
            ComposerCommand::Compact => None,
        };
        if let Some(error) = error {
            self.states.get_mut(&id).unwrap().error = Some(error);
            cx.notify();
            return true;
        }
        self.popup = None;
        self.command_pending.insert(id);
        self.states.get_mut(&id).unwrap().error = None;
        let queue = self.services.queue.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = queue.compact(id).await.map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::CompactionAccepted(id, draft, result));
        });
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started_chat() -> Chat {
        // The value `ChatService::start_chat` returns and `started_chat` inserts.
        Chat {
            id: Uuid::new_v4(),
            title: "First message".into(),
            created_at: chrono::Utc::now(),
            binding: None,
            archived_at: None,
        }
    }

    fn binding(provider: Provider) -> ExecutionBinding {
        ExecutionBinding {
            adapter_key: provider.key().into(),
            native_session_id: "native".into(),
            instructions_fingerprint: None,
        }
    }

    #[test]
    fn chat_started_this_run_allows_compact_once_its_turn_binding_is_reloaded() {
        let mut chats = vec![started_chat()];
        let id = chats[0].id;
        assert!(lacks_provider_session(&chats, id, Provider::Codex));

        refresh_binding(&mut chats, id, Some(binding(Provider::Codex)));

        assert!(!lacks_provider_session(&chats, id, Provider::Codex));
        assert_eq!(chats[0].title, "First message");
    }

    #[test]
    fn provider_switch_is_allowed_after_the_new_providers_turn_is_reloaded() {
        let mut chats = vec![started_chat()];
        let id = chats[0].id;
        refresh_binding(&mut chats, id, Some(binding(Provider::Codex)));
        assert!(lacks_provider_session(&chats, id, Provider::Claude));

        refresh_binding(&mut chats, id, Some(binding(Provider::Claude)));

        assert!(!lacks_provider_session(&chats, id, Provider::Claude));
        assert!(lacks_provider_session(&chats, id, Provider::Codex));
    }

    #[test]
    fn reload_for_an_unlisted_chat_changes_nothing() {
        let mut chats = vec![started_chat()];
        refresh_binding(&mut chats, Uuid::new_v4(), Some(binding(Provider::Codex)));
        assert!(chats[0].binding.is_none());
        assert!(lacks_provider_session(
            &chats,
            Uuid::new_v4(),
            Provider::Codex
        ));
    }
}
