//! Forward queue events once. Only turn lifecycle changes need background work.
use super::*;

#[derive(Clone)]
pub(crate) enum Observation {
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

enum Notice {
    Turn(Observation),
    Settled(oneshot::Sender<()>),
}

pub struct WatchedQueue {
    pub events: mpsc::UnboundedReceiver<QueueEvent>,
    workers: [mpsc::UnboundedSender<Notice>; 2],
}

impl WatchedQueue {
    /// Wait for both workers to process the events already forwarded.
    pub async fn settled(&self) {
        for worker in &self.workers {
            let (done, wait) = oneshot::channel();
            if worker.send(Notice::Settled(done)).is_ok() {
                let _ = wait.await;
            }
        }
    }
}

fn worker<F: Future<Output = ()> + Send + 'static>(
    observe: impl Fn(Observation) -> F + Send + 'static,
) -> mpsc::UnboundedSender<Notice> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(notice) = rx.recv().await {
            match notice {
                Notice::Turn(turn) => observe(turn).await,
                Notice::Settled(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    tx
}

/// Keep the two workers independent so storage work never blocks streaming.
pub fn watch_queue(
    mut input: mpsc::UnboundedReceiver<QueueEvent>,
    linked: Arc<LinkedChatService>,
    scheduler: Arc<SchedulerService>,
) -> WatchedQueue {
    let (output, events) = mpsc::unbounded_channel();
    let _ = linked.queue_events.set(output.downgrade());
    let service = linked.clone();
    let links = worker(move |turn| service.clone().observe(turn));
    let service = scheduler.clone();
    let schedules = worker(move |turn| service.clone().observe(turn));
    let workers = [links.clone(), schedules.clone()];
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
                linked.describe_start_chat(*chat_id, preview).await;
            }

            if let Some(turn) = Observation::of(&event) {
                if scheduler.tracks(&turn) {
                    let _ = schedules.send(Notice::Turn(turn.clone()));
                }
                let _ = links.send(Notice::Turn(turn));
            }
            if output.send(event).is_err() {
                break;
            }
        }
    });
    WatchedQueue { events, workers }
}
