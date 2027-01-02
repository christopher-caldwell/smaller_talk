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
        let typed = text.trim_start();
        // A bare command word, or `/extension` followed by something to complete.
        let word = typed.strip_prefix('/').is_some_and(|s| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        }) && typed != "/extension";
        let arguments = typed.starts_with("/extension ") && !typed.contains('\n');
        if word || arguments && !self.command_completions(typed).is_empty() {
            if self
                .command_dismissed
                .as_ref()
                .is_none_or(|(chat, dismissed)| *chat != id || dismissed != text)
            {
                self.popup = Some(Popup::Commands);
                self.command_query = typed.into();
                self.popup_index = 0;
            }
            self.draft_changed(id, cx);
            cx.notify();
            return true;
        }
        if matches!(self.popup, Some(Popup::Commands)) {
            self.popup = None;
        }
        false
    }

    /// What `typed` can be completed to, with a label for each.
    fn command_completions(&self, typed: &str) -> Vec<(String, String)> {
        let entry = |label: &str, text: &str| (label.to_owned(), text.to_owned());
        let mut all = Vec::new();
        if let Some(rest) = typed.strip_prefix("/extension ") {
            let ids = |action: &str| -> Vec<(String, String)> {
                self.managed_extension_ids()
                    .into_iter()
                    .map(|id| {
                        let text = format!("/extension {action} {id}");
                        (text.clone(), text)
                    })
                    .collect()
            };
            all = match rest.split_once(' ') {
                Some((action @ ("update" | "uninstall"), _)) => ids(action),
                Some(_) => Vec::new(),
                None => vec![
                    entry("list · Show and toggle", "/extension list"),
                    entry("install · Folder or GitHub URL", "/extension install "),
                    entry("update · Review a newer copy", "/extension update "),
                    entry("uninstall · Remove", "/extension uninstall "),
                ],
            };
        } else {
            if "/compact".starts_with(typed)
                && self
                    .active()
                    .is_some_and(|id| self.compaction_unavailable(id).is_none())
            {
                all.push(entry("/compact · Reduce conversation context", "/compact"));
            }
            if "/usage".starts_with(typed) {
                all.push(entry("/usage · Show provider usage", "/usage"));
            }
            if "/extension".starts_with(typed) {
                all.push(entry("/extension · Install and manage", "/extension "));
            }
        }
        all.retain(|(_, text)| {
            text.starts_with(typed)
                && (matches!(text.as_str(), "/compact" | "/usage")
                    || text.trim_end() != typed.trim_end())
        });
        all
    }

    pub(super) fn command_choices(&self) -> Vec<PickerChoice> {
        self.command_completions(&self.command_query)
            .into_iter()
            .map(|(label, text)| PickerChoice {
                label,
                selected: false,
                action: PickerAction::Command(text),
            })
            .collect()
    }

    pub(super) fn render_commands(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut content = div()
            .flex()
            .flex_col()
            .child(muted("Commands · Skills use $name"));
        let choices = self.command_choices();
        for (index, choice) in choices.iter().enumerate() {
            let PickerAction::Command(text) = choice.action.clone() else {
                continue;
            };
            let id = if text == "/compact" {
                "compact-command".into()
            } else {
                element_id("command", &text)
            };
            content = content.child(
                button(id, choice.label.clone())
                    .when(index == self.popup_index && choices.len() > 1, |b| {
                        b.bg(rgb(PANEL_HOVER))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.accept_command(text.clone(), window, cx)
                    })),
            );
        }
        let compact = self.command_query.len() > 1 && "/compact".starts_with(&self.command_query)
            || self.command_query == "/";
        let reason = self.active().and_then(|id| self.compaction_unavailable(id));
        if compact && let Some(reason) = reason {
            content = content
                .child(
                    button(
                        "compact-command",
                        "/compact  ·  Reduce conversation context",
                    )
                    .tab_stop(false)
                    .text_color(rgb(MUTED)),
                )
                .child(muted(reason));
        } else if choices.is_empty() {
            content = content.child(muted(
                "Unsupported command. Available commands are /usage, /compact, and /extension.",
            ));
        }
        content
    }

    pub(super) fn accept_command(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.active() else {
            return;
        };
        // A completion that takes an argument offers the next choices.
        let more = text.ends_with(' ');
        self.command_dismissed = (!more).then(|| (id, text.clone()));
        self.states[&id]
            .composer
            .update(cx, |e, cx| e.set_content(text, window, cx));
        if !more {
            self.dismiss_popup(window, cx);
        }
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
            ComposerCommand::Usage => {
                let provider = state.preferences.execution.provider;
                if !draft.attachments.is_empty()
                    || !draft.skills.is_empty()
                    || !state.panel_context.is_empty()
                    || !state.annotations.is_empty()
                {
                    Some(
                        "Use /usage alone, without attachments, skills, context, or annotations."
                            .into(),
                    )
                } else {
                    self.popup = None;
                    self.command_pending.insert(id);
                    self.command_notices.remove(&id);
                    self.states.get_mut(&id).unwrap().error = None;
                    let conversation = self.services.conversation.clone();
                    let sender = self.sender.clone();
                    self.services.runtime.spawn(async move {
                        let result = conversation
                            .provider_usage(provider)
                            .await
                            .map_err(|error| error.to_string());
                        let _ = sender.send(UiEvent::UsageReported(id, provider, draft, result));
                    });
                    cx.notify();
                    return true;
                }
            }
            ComposerCommand::Extension(command) => {
                if !draft.attachments.is_empty()
                    || !draft.skills.is_empty()
                    || !state.panel_context.is_empty()
                    || !state.annotations.is_empty()
                {
                    Some("Send /extension alone: remove attachments, skills, attached context and annotations first.".into())
                } else {
                    self.popup = None;
                    self.run_extension_command(id, command, cx);
                    return true;
                }
            }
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

    #[cfg(unix)]
    #[gpui::test]
    fn usage_button_works_without_a_model_catalog(cx: &mut gpui::TestAppContext) {
        use crate::shell::run_blocks::tests::{Harness, click, wait};
        use std::os::unix::fs::PermissionsExt;

        let mut harness = Harness::new();
        let chat = harness.chat;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("agy");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
[ "$*" = 'usage --json' ] || exit 1
cat <<'JSON'
{"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini","buckets":[{"name":"Shared","remaining_fraction":0.5}]}]}}}
JSON
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (view, cx) = harness.open("Previous reply", cx);
        view.update_in(cx, |view, window, cx| {
            view.app_settings.provider_mut(Provider::Gemini).enabled = true;
            view.services
                .providers
                .configure(Provider::Gemini, cli, true);
            let state = view.states.get_mut(&chat).unwrap();
            state.preferences.execution.provider = Provider::Gemini;
            state.composer.update(cx, |editor, cx| {
                editor.set_content("/usage".into(), window, cx)
            });
            view.command_dismissed = Some((chat, "/usage".into()));
            view.popup = None;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.selected_model(chat).is_none()));
        click("send-message", cx);
        wait(&view, cx, |view| view.command_notices.contains_key(&chat));
        view.read_with(cx, |view, cx| {
            assert_eq!(view.command_notices[&chat], "Gemini · Shared · 50% left");
            assert!(view.states[&chat].composer.read(cx).text().is_empty());
        });
        assert!(harness.sent().is_empty());
    }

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
