//! Wakes a parent when a child it drove finishes a turn. The watcher sits between the queue
//! coordinator and the desktop: it passes every event on unchanged and acts on a copy of what
//! it needs, one observation at a time.
use super::*;

pub(super) enum Observation {
    Started(Uuid),
    UserMessage {
        chat: Uuid,
        message: Uuid,
    },
    /// The user's answer to a question the turn asked them.
    UserAnswer {
        chat: Uuid,
        message: Uuid,
    },
    Waiting(Uuid),
    Resumed(Uuid),
    Finished {
        chat: Uuid,
        outcome: TurnOutcome,
        error: Option<String>,
    },
    Settled(oneshot::Sender<()>),
}

impl Observation {
    fn of(event: &QueueEvent) -> Option<Self> {
        Some(match event {
            QueueEvent::Started(chat) => Self::Started(*chat),
            QueueEvent::Conversation(ConversationEvent::UserMessage(message)) => {
                Self::UserMessage {
                    chat: message.chat_id,
                    message: message.id,
                }
            }
            QueueEvent::Conversation(ConversationEvent::UserAnswer(message)) => Self::UserAnswer {
                chat: message.chat_id,
                message: message.id,
            },
            QueueEvent::Conversation(ConversationEvent::Interaction {
                chat_id,
                interaction,
            }) if !interaction.deferred => Self::Waiting(*chat_id),
            QueueEvent::Conversation(ConversationEvent::InteractionResolved {
                chat_id, ..
            }) => Self::Resumed(*chat_id),
            QueueEvent::Finished(chat, result) => Self::Finished {
                chat: *chat,
                outcome: match result {
                    Ok(()) => TurnOutcome::Completed,
                    Err(QueueError::Stopped) => TurnOutcome::Stopped,
                    Err(_) => TurnOutcome::Failed,
                },
                error: result.as_ref().err().map(ToString::to_string),
            },
            _ => return None,
        })
    }
}

impl LinkedChatService {
    /// Pass the coordinator's events on to `output`, watching them for finished turns.
    pub fn watch(
        self: &Arc<Self>,
        mut input: mpsc::UnboundedReceiver<QueueEvent>,
        output: mpsc::UnboundedSender<QueueEvent>,
    ) {
        let (observations, mut pending) = mpsc::unbounded_channel();
        let _ = self.observations.set(observations.clone());
        let _ = self.queue_events.set(output.downgrade());
        let describer = self.clone();
        tokio::spawn(async move {
            while let Some(mut event) = input.recv().await {
                // A start_chat approval says which provider and model the chat would get.
                if let QueueEvent::Conversation(ConversationEvent::Interaction {
                    chat_id,
                    interaction,
                }) = &mut event
                    && let InteractionKind::Approval(presentation) = &mut interaction.kind
                    && let Some(preview) = &mut presentation.linked_chat
                {
                    describer.describe_start_chat(*chat_id, preview).await;
                }
                if let Some(observation) = Observation::of(&event) {
                    let _ = observations.send(observation);
                }
                if output.send(event).is_err() {
                    break;
                }
            }
        });
        let service = self.clone();
        tokio::spawn(async move {
            while let Some(observation) = pending.recv().await {
                service.observe(observation).await;
            }
        });
    }

    /// Wait until every event passed on so far has been acted on.
    pub async fn settled(&self) {
        let (done, wait) = oneshot::channel();
        if let Some(observations) = self.observations.get()
            && observations.send(Observation::Settled(done)).is_ok()
        {
            let _ = wait.await;
        }
    }

    async fn observe(&self, observation: Observation) {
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
            Observation::Settled(done) => {
                let _ = done.send(());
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
        if !self
            .ports
            .settings
            .app_settings()
            .await?
            .linked_chats_enabled
        {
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
        let answer = self.turn_answer(chat, &inputs).await?;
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

    /// The original answer of the turn's last reply, if it wrote one.
    pub(super) async fn turn_answer(
        &self,
        chat: Uuid,
        inputs: &[Uuid],
    ) -> Result<Option<String>, PersistenceError> {
        let messages = self.ports.messages.list_messages(chat).await?;
        let start = messages
            .iter()
            .position(|m| inputs.contains(&m.id))
            .unwrap_or(messages.len());
        // A later turn may already have been saved by the time this one is looked at.
        let Some(reply) = messages[start..]
            .iter()
            .take_while(|m| m.role != MessageRole::User || inputs.contains(&m.id))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .find(|m| m.role == MessageRole::Assistant)
        else {
            return Ok(None);
        };
        Ok(Some(self.original_answer(reply).await?))
    }
}
