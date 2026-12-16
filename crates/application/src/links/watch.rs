use super::*;

impl LinkedChatService {
    pub(crate) async fn observe(self: Arc<Self>, observation: Observation) {
        match observation {
            Observation::Started(chat) => {
                let mut live = self.live();
                live.status.insert(chat, LiveStatus::Running);
                live.inputs.insert(chat, Vec::new());
            }
            Observation::UserAnswer { chat, message } => {
                self.live().inputs.entry(chat).or_default().push(message);
            }
            Observation::Waiting(chat) => {
                self.live().status.insert(chat, LiveStatus::Waiting);
            }
            Observation::Resumed(chat) => {
                let mut live = self.live();
                if live.status.get(&chat) == Some(&LiveStatus::Waiting) {
                    live.status.insert(chat, LiveStatus::Running);
                }
            }
            Observation::UserMessage { chat, message } => {
                {
                    let mut live = self.live();
                    live.inputs.entry(chat).or_default().push(message);
                    if live.pending_note.get(&chat) == Some(&message) {
                        live.pending_note.remove(&chat);
                    }
                }
                if let Err(error) = self.user_message(chat, message).await {
                    DiagnosticEvent::new("linked_chats", "origin_check_failed")
                        .chat(chat)
                        .detail(error_chain(&error))
                        .record();
                }
            }
            Observation::Finished {
                chat,
                outcome,
                error,
            } => {
                let (inputs, messaged_parent) = {
                    let mut live = self.live();
                    live.status.insert(chat, LiveStatus::Finished(outcome));
                    (
                        live.inputs.remove(&chat).unwrap_or_default(),
                        live.messaged_parent.remove(&chat),
                    )
                };
                if let Err(error) = self.answer_questions(chat, outcome, &inputs).await {
                    DiagnosticEvent::new("linked_chats", "answer_failed")
                        .chat(chat)
                        .detail(error_chain(&error))
                        .record();
                }
                if let Err(error) = self
                    .finished(chat, outcome, error, inputs, messaged_parent)
                    .await
                {
                    DiagnosticEvent::new("linked_chats", "wake_failed")
                        .chat(chat)
                        .detail(error_chain(&error))
                        .record();
                }
            }
        }
    }

    /// A message the user wrote in a parent gives its links their wake-ups back.
    async fn user_message(&self, chat: Uuid, message: Uuid) -> Result<(), PersistenceError> {
        if self.ports.store.origin(message).await?.is_none() {
            self.ports.store.reset_wakeups(chat).await?;
        }
        Ok(())
    }

    async fn finished(
        &self,
        chat: Uuid,
        outcome: TurnOutcome,
        error: Option<String>,
        inputs: Vec<Uuid>,
        messaged_parent: bool,
    ) -> Result<(), LinkedChatError> {
        let skip = |reason: &'static str| {
            DiagnosticEvent::new("linked_chats", "wake_skipped")
                .chat(chat)
                .fact("reason", reason)
                .record();
            Ok(())
        };
        let Some(link) = self.ports.store.link_of_child(chat).await? else {
            return Ok(());
        };
        // The user stopped it: waking the parent would only have it send the work again.
        if outcome == TurnOutcome::Stopped {
            return skip("stopped");
        }
        if messaged_parent {
            return skip("already_messaged");
        }
        let mut parent_driven = false;
        for message in &inputs {
            if self
                .ports
                .store
                .origin(*message)
                .await?
                .is_some_and(|origin| {
                    origin.origin_chat_id == link.parent
                        && matches!(origin.kind, OriginKind::Brief | OriginKind::Message)
                })
            {
                parent_driven = true;
                break;
            }
        }
        if !parent_driven {
            return skip("user_driven");
        }
        if !self.offered().await? {
            return skip("setting_off");
        }
        match self.ports.chats.find_chat(link.parent).await? {
            Some(parent) if parent.archived_at.is_none() => {}
            _ => return skip("parent_archived"),
        }
        let Some(child) = self.ports.chats.find_chat(chat).await? else {
            return skip("child_deleted");
        };
        let Some(count) = self
            .ports
            .store
            .count_wakeup(chat, MAX_AUTOMATIC_WAKEUPS)
            .await?
        else {
            return skip("wakeup_cap");
        };
        let answer = self.ports.store.turn_answer(chat, &inputs).await?;
        let answer = match (outcome, error) {
            (TurnOutcome::Failed, Some(error)) if answer.is_none() => error,
            (TurnOutcome::Failed, Some(error)) => {
                format!("{error}\n{}", answer.unwrap_or_default())
            }
            _ => answer.unwrap_or_default(),
        };
        let mut note = linked_chat_note(&child.title, chat, outcome, &answer);
        if count >= MAX_AUTOMATIC_WAKEUPS {
            note.push('\n');
            note.push_str(WAKEUPS_PAUSED_NOTE);
        }
        match self
            .deliver(link.parent, chat, OriginKind::Note, note)
            .await
        {
            Ok(outcome) => {
                DiagnosticEvent::new("linked_chats", "parent_woken")
                    .chat(link.parent)
                    .fact("child", chat.to_string())
                    .fact("merged", matches!(outcome, LinkedEnqueueOutcome::Merged(_)))
                    .fact("wakeups", count)
                    .record();
                Ok(())
            }
            // A full queue drops the note; list_linked_chats still shows the outcome.
            Err(LinkedChatError::Refused(reason)) => {
                self.ports.store.return_wakeup(chat).await?;
                DiagnosticEvent::new("linked_chats", "wake_dropped")
                    .chat(link.parent)
                    .detail(reason)
                    .record();
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}
