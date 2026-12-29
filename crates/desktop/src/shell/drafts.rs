use super::*;

/// Reconcile a first send that committed before the UI could acknowledge it.
/// A queued message owns its submitted content; preserve only subsequent edits.
pub(super) fn recover_started_chat(
    session: &mut SessionState,
    chats: &[Chat],
) -> Option<(Uuid, Draft)> {
    let draft = session.new_chat.as_ref()?;
    let id = match Uuid::parse_str(&draft.id) {
        Ok(id) => id,
        Err(_) => {
            session.new_chat = None;
            return None;
        }
    };
    if !chats.iter().any(|chat| chat.id == id) {
        return None;
    }
    let remaining = draft.remaining_draft();
    session.new_chat = None;
    (!remaining.text.is_empty()
        || !remaining.attachments.is_empty()
        || !remaining.panel_context.is_empty())
    .then_some((id, remaining))
}

impl ChatsView {
    pub(super) fn is_new_chat(&self, id: Uuid) -> bool {
        self.session
            .new_chat
            .as_ref()
            .is_some_and(|draft| draft.id == id.to_string())
    }

    pub(super) fn new_chat(&mut self, cx: &mut Context<Self>) {
        self.set_management(None, cx);
        if self.session.new_chat.is_none() {
            self.session.new_chat = Some(NewChatDraft {
                id: Uuid::new_v4().to_string(),
                preferences: ChatPreferences {
                    execution: self.new_chat_settings().unwrap_or_default(),
                    ..Default::default()
                },
                draft: Draft::default(),
                submitted: None,
            });
        }
        if let Some(draft) = &self.session.new_chat
            && let Ok(id) = Uuid::parse_str(&draft.id)
        {
            self.metadata.insert(id, draft.preferences.clone());
            self.open_chat(id, None, cx);
        }
    }

    pub(super) fn new_chat_in_project(&mut self, project_id: Uuid, cx: &mut Context<Self>) {
        if !self.projects.iter().any(|project| project.id == project_id) {
            return;
        }
        if self
            .session
            .new_chat
            .as_ref()
            .is_some_and(|draft| draft.submitted.is_some())
        {
            self.banner =
                Some("Wait for the current chat to start before changing projects.".into());
            cx.notify();
            return;
        }
        self.new_chat(cx);
        if let Some(id) = self.active() {
            let mut preferences = self.metadata.get(&id).cloned().unwrap_or_default();
            preferences.project_id = Some(project_id.to_string());
            self.save_preferences(id, preferences, cx);
        }
    }

    pub(super) fn save_new_chat_draft(&mut self, cx: &Context<Self>) {
        if let Some(draft) = &mut self.session.new_chat
            && let Ok(id) = Uuid::parse_str(&draft.id)
            && let Some(state) = self.states.get(&id).filter(|state| state.loaded)
        {
            draft.draft = state.composer.read(cx).draft(state.attachments.clone());
            draft.draft.panel_context.clone_from(&state.panel_context);
            draft.preferences = state.preferences.clone();
        }
    }

    pub(super) fn can_discard_new_chat(&self, id: Uuid) -> bool {
        self.is_new_chat(id)
            && !self
                .states
                .get(&id)
                .is_some_and(|state| state.enqueue_pending)
    }

    pub(super) fn request_discard_new_chat(
        &mut self,
        id: Uuid,
        anchor: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_discard_new_chat(id) {
            return;
        }
        self.save_new_chat_draft(cx);
        let has_content = self.session.new_chat.as_ref().is_some_and(|chat| {
            !chat.draft.text.is_empty()
                || !chat.draft.skills.is_empty()
                || !chat.draft.attachments.is_empty()
                || !chat.draft.panel_context.is_empty()
        }) || self.states.get(&id).is_some_and(|state| {
            state.importing || !state.panel_context.is_empty() || !state.annotations.is_empty()
        });
        if has_content {
            self.open_context(Popup::DiscardNewChat(id), anchor, window, cx);
        } else {
            self.discard_new_chat(id, cx);
        }
    }

    pub(super) fn discard_new_chat(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if !self.can_discard_new_chat(id) {
            return;
        }
        self.session.new_chat = None;
        // Remove the composer before closing so close_tab cannot save the discarded draft.
        self.states.remove(&id);
        self.metadata.remove(&id);
        self.session.scroll_positions.remove(&id.to_string());
        if self.tab_index(id).is_some() {
            self.close_tab(id, cx);
        } else {
            self.popup = None;
            self.focus_composer = true;
            self.save_session();
            cx.notify();
        }
    }

    pub(super) fn started_chat(
        &mut self,
        id: Uuid,
        draft: Draft,
        result: Result<Chat, String>,
        cx: &mut Context<Self>,
    ) {
        let result = match result {
            Ok(chat) => {
                if self.is_new_chat(id) {
                    self.session.new_chat = None;
                }
                self.chats.insert(0, chat);
                Ok(())
            }
            Err(error) => {
                if let Some(new_chat) = self
                    .session
                    .new_chat
                    .as_mut()
                    .filter(|chat| chat.id == id.to_string())
                {
                    new_chat.submitted = None;
                }
                Err(error)
            }
        };
        self.apply_event(UiEvent::Enqueued(id, draft, result), cx);
        self.save_session();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::run_blocks::tests::{Harness, click};

    fn pending(id: Uuid) -> NewChatDraft {
        NewChatDraft {
            id: id.to_string(),
            preferences: ChatPreferences::default(),
            draft: Draft {
                skills: Vec::new(),
                text: "first message".into(),
                ..Default::default()
            },
            submitted: None,
        }
    }

    #[gpui::test]
    fn sidebar_discards_unsent_chats_and_confirms_drafts_with_content(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut harness = Harness::new();
        let saved_chat = harness.chat;
        let (view, cx) = harness.open("Saved reply", cx);
        cx.simulate_resize(gpui::size(px(1000.), px(700.)));
        let project = Uuid::new_v4();
        let empty = view.update(cx, |v, cx| {
            v.projects.push(Project {
                id: project,
                name: "Test project".into(),
                folder: None,
            });
            v.session.sidebar_collapsed = false;
            v.new_chat_in_project(project, cx);
            v.active().unwrap()
        });
        cx.run_until_parked();
        click("discard-chat-draft", cx);
        view.update(cx, |v, _| {
            assert!(v.session.new_chat.is_none());
            assert!(v.tab_index(empty).is_none());
            assert_eq!(v.active(), Some(saved_chat));
        });
        assert!(cx.debug_bounds("discard-chat-draft").is_none());

        let draft = view.update_in(cx, |v, window, cx| {
            v.new_chat(cx);
            let id = v.active().unwrap();
            v.states[&id].composer.update(cx, |composer, cx| {
                composer.set_content("Keep this until confirmed".into(), window, cx);
            });
            v.close_tab(id, cx);
            id
        });
        assert_ne!(draft, empty);
        cx.run_until_parked();
        click("discard-chat-draft", cx);
        view.update(cx, |v, _| {
            assert!(matches!(v.popup, Some(Popup::DiscardNewChat(id)) if id == draft));
            assert!(v.is_new_chat(draft));
        });
        click("keep-chat-draft", cx);
        view.update(cx, |v, _| {
            assert!(v.popup.is_none());
            assert_eq!(
                v.session.new_chat.as_ref().unwrap().draft.text,
                "Keep this until confirmed"
            );
        });
        click("discard-chat-draft", cx);
        click("confirm-discard-chat-draft", cx);
        let persisted = view.update(cx, |v, cx| {
            assert!(v.session.new_chat.is_none());
            assert!(!v.states.contains_key(&draft));
            assert_eq!(v.active(), Some(saved_chat));
            assert_eq!(v.chats.len(), 1);
            v.persist_all(cx)
        });
        harness.runtime.block_on(persisted).unwrap();
        let session = harness
            .runtime
            .block_on(harness.services.workspace.session())
            .unwrap();
        assert!(session.new_chat.is_none());
        assert_eq!(session.open_tabs, [saved_chat.to_string()]);
    }

    #[test]
    fn unsent_draft_stays_outside_history_and_survives_reconciliation() {
        let draft = pending(Uuid::new_v4());
        let mut session = SessionState {
            new_chat: Some(draft.clone()),
            ..Default::default()
        };
        assert!(recover_started_chat(&mut session, &[]).is_none());
        assert_eq!(session.new_chat, Some(draft));
    }

    #[test]
    fn acknowledged_first_send_is_not_restored_as_another_draft() {
        let id = Uuid::new_v4();
        let mut draft = pending(id);
        draft.submitted = Some(draft.draft.clone());
        let mut session = SessionState {
            new_chat: Some(draft),
            ..Default::default()
        };
        let chats = [Chat {
            archived_at: None,
            id,
            title: "first message".into(),
            created_at: chrono::Utc::now(),
            binding: None,
        }];
        assert!(recover_started_chat(&mut session, &chats).is_none());
        assert!(session.new_chat.is_none());
    }

    #[test]
    fn edits_after_first_send_survive_restart_without_resending_original() {
        let id = Uuid::new_v4();
        let mut draft = pending(id);
        draft.submitted = Some(draft.draft.clone());
        draft.draft.text = "next message 🦀".into();
        let expected = draft.draft.clone();
        let mut session = SessionState {
            new_chat: Some(draft),
            ..Default::default()
        };
        let chats = [Chat {
            archived_at: None,
            id,
            title: "first message".into(),
            created_at: chrono::Utc::now(),
            binding: None,
        }];
        assert_eq!(
            recover_started_chat(&mut session, &chats),
            Some((id, expected))
        );
        assert!(session.new_chat.is_none());
    }
}

/// Archived chats cannot reappear through a stale session snapshot after a crash.
pub(super) fn restore_tabs(session: &mut SessionState, chats: &[Chat]) {
    session.open_tabs.retain(|id| {
        chats
            .iter()
            .any(|c| c.id.to_string() == *id && c.archived_at.is_none())
            || session
                .new_chat
                .as_ref()
                .is_some_and(|draft| draft.id == *id)
    });
    session.active_tab = session
        .active_tab
        .take()
        .filter(|id| session.open_tabs.contains(id))
        .or_else(|| session.open_tabs.last().cloned());
}

#[cfg(test)]
mod archive_restart_tests {
    use super::*;
    #[test]
    fn stale_archived_tabs_and_panes_are_cleared_while_other_tabs_survive() {
        let archived = Uuid::from_u128(1);
        let available = Uuid::from_u128(2);
        let now = chrono::Utc::now();
        let chats = [
            Chat {
                id: archived,
                title: "Archived".into(),
                created_at: now,
                binding: None,
                archived_at: Some(now),
            },
            Chat {
                id: available,
                title: "Active".into(),
                created_at: now,
                binding: None,
                archived_at: None,
            },
        ];
        let mut session = SessionState {
            open_tabs: vec![archived.to_string(), available.to_string()],
            active_tab: Some(archived.to_string()),
            pane_layout: Some(PaneLayout {
                focused: 0,
                root: PaneNode::Pane {
                    id: 0,
                    chat: Some(archived),
                },
            }),
            ..Default::default()
        };
        restore_tabs(&mut session, &chats);
        assert_eq!(session.open_tabs, vec![available.to_string()]);
        assert_eq!(session.active_tab, Some(available.to_string()));
        let panes = super::super::panes::Panes::restore(
            session.pane_layout.as_ref().unwrap(),
            &[available],
        )
        .unwrap();
        assert_eq!(panes.snapshot().root, PaneNode::Pane { id: 0, chat: None });
    }
}
