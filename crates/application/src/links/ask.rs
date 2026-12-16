//! `ask_chat`: one question to an existing chat the user names, sent only once they have seen
//! it, with only the answer to that question brought back.
use super::*;
use crate::schedules::folder_name;

impl LinkedChatService {
    /// Show the user a card to send `question` to the chat titled `title`. The card stays until
    /// they answer it, and the question is queued there only if they approve. Returns that
    /// chat's title.
    pub async fn ask_chat(
        self: &Arc<Self>,
        caller: Uuid,
        title: &str,
        question: &str,
    ) -> Result<String, LinkedChatError> {
        self.require_enabled().await?;
        let question = question.trim();
        if question.is_empty() {
            return Err(refused("The question is empty."));
        }
        let asker = self.asker(caller).await?;
        // Only an exact title: nothing here tells the agent which other chats there are.
        let wanted = title.trim().to_lowercase();
        let mut matches = self
            .ports
            .chats
            .list_chats()
            .await?
            .into_iter()
            .filter(|chat| {
                chat.archived_at.is_none() && chat.title.trim().to_lowercase() == wanted
            });
        let (Some(found), None) = (matches.next(), matches.next()) else {
            return Err(refused(
                "No single chat has that title. Ask the user for the chat's unique title; they can rename it. Do not guess.",
            ));
        };
        if found.id == caller {
            return Err(refused("That is this chat. Name a different chat."));
        }
        let card = self.question_card(&asker, &found, question).await?;
        let service = self.clone();
        let (target, question) = (found.id, question.to_owned());
        self.ports
            .approvals
            .offer(caller, "Ask another chat?", card, async move {
                service.send_question(caller, target, &question).await;
            })
            .map_err(|error| refused(format!("Nothing was shown to the user: {error}")))?;
        Ok(found.title)
    }

    /// Queue an approved question. The turn that asked may be long over, so a failure is shown
    /// to the user in the asking chat.
    async fn send_question(&self, caller: Uuid, target: Uuid, question: &str) {
        let sent = async {
            // The card can stay open for days.
            self.require_enabled().await?;
            let asker = self.asker(caller).await?;
            let target = self
                .ports
                .chats
                .find_chat(target)
                .await?
                .filter(|chat| chat.archived_at.is_none())
                .ok_or_else(|| refused("that chat was archived or deleted"))?;
            let text = chat_question(&asker.title, caller, question);
            self.deliver(target.id, caller, OriginKind::Question, text)
                .await?;
            DiagnosticEvent::new("linked_chats", "question_queued")
                .chat(caller)
                .fact("target", target.id.to_string())
                .record();
            Ok::<_, LinkedChatError>(())
        }
        .await;
        if let Err(error) = sent
            && let Some(events) = self.queue_events.get().and_then(|e| e.upgrade())
        {
            let _ = events.send(QueueEvent::Error(
                caller,
                format!("The question was not sent: {error}").into(),
            ));
        }
    }

    /// The calling chat, once it is allowed to ask.
    async fn asker(&self, caller: Uuid) -> Result<Chat, LinkedChatError> {
        let chat = self
            .ports
            .chats
            .find_chat(caller)
            .await?
            .ok_or_else(|| refused("This chat no longer exists."))?;
        if chat.archived_at.is_some() {
            return Err(refused("This chat is archived."));
        }
        if self.is_scheduled_run(caller).await? {
            return Err(refused(
                "A chat started by a schedule cannot ask other chats. Do the work in this chat.",
            ));
        }
        Ok(chat)
    }

    async fn question_card(
        &self,
        asker: &Chat,
        target: &Chat,
        question: &str,
    ) -> Result<ApprovalPresentation, LinkedChatError> {
        let preferences = self.ports.workspace.preferences(target.id).await?;
        let projects = self.ports.workspace.list_projects().await?;
        let project = folder_name(&projects, preferences.project_id.as_deref());
        let fields = [
            ("From", asker.title.as_str()),
            ("To", target.title.as_str()),
            ("Provider", preferences.execution.provider.label()),
            ("Project", project.as_str()),
            ("Question", question),
        ]
        .into_iter()
        .map(|(label, value)| ApprovalField {
            label: label.into(),
            value: value.into(),
            monospace: false,
        })
        .collect();
        Ok(ApprovalPresentation {
            action: ApprovalAction::AskChat,
            fields,
            explanation: Some("Its answer is sent back to this chat automatically.".into()),
            raw_arguments: serde_json::to_string_pretty(&serde_json::json!({
                "to": target.id,
                "title": target.title,
                "question": question,
            }))
            .unwrap_or_default(),
            allow_label: "Approve".into(),
            linked_chat: None,
        })
    }

    /// Send the asking chat the answer of a finished turn that had a question among its inputs.
    pub(super) async fn answer_questions(
        &self,
        chat: Uuid,
        outcome: TurnOutcome,
        inputs: &[Uuid],
    ) -> Result<(), LinkedChatError> {
        // The user stopped it: nothing of the turn is shared.
        if outcome == TurnOutcome::Stopped {
            return Ok(());
        }
        for input in inputs {
            let Some(origin) = self
                .ports
                .store
                .origin(*input)
                .await?
                .filter(|origin| origin.kind == OriginKind::Question)
            else {
                continue;
            };
            if !self.offered().await? {
                return Ok(());
            }
            let asker = origin.origin_chat_id;
            if self
                .ports
                .chats
                .find_chat(asker)
                .await?
                .is_none_or(|chat| chat.archived_at.is_some())
            {
                continue;
            }
            let Some(target) = self.ports.chats.find_chat(chat).await? else {
                return Ok(());
            };
            // A retry replays accepted steering without another UserMessage event.
            let workspace = &self.ports.workspace;
            let mixed = inputs.len() > 1
                || !workspace
                    .accepted_turn_inputs(chat, *input)
                    .await?
                    .is_empty();
            let answer = if mixed || outcome != TurnOutcome::Completed {
                None
            } else {
                self.ports
                    .store
                    .turn_answer(chat, inputs)
                    .await?
                    .filter(|answer| !answer.trim().is_empty())
            };
            let reply = match &answer {
                Some(answer) => QuestionReply::Answer(answer),
                None if mixed => QuestionReply::NotShared(
                    "Other messages joined that turn, so its answer was not shared. The user can read it in that chat.",
                ),
                None if outcome == TurnOutcome::Failed => {
                    QuestionReply::NotShared("The turn failed before it answered.")
                }
                None => QuestionReply::NotShared("The turn ended without an answer."),
            };
            let note = chat_answer(&target.title, chat, reply);
            if let Err(error) = self.deliver(asker, chat, OriginKind::Note, note).await {
                // Not retried: the user is told, and the answer stays in the chat that gave it.
                if let Some(events) = self.queue_events.get().and_then(|e| e.upgrade()) {
                    let _ = events.send(QueueEvent::Error(
                        asker,
                        format!(
                            "The answer from \"{}\" could not be delivered: {error}",
                            target.title
                        )
                        .into(),
                    ));
                }
                return Err(error);
            }
        }
        Ok(())
    }
}
