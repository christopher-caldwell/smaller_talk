//! Watches the queue's events for the turns of scheduled runs. Like the linked-chat watcher,
//! it passes every event on unchanged and acts on a copy of what it needs, one at a time.
use super::*;
use tokio::sync::oneshot;

pub(super) enum Observation {
    Waiting(Uuid),
    Resumed(Uuid),
    Finished {
        chat: Uuid,
        result: Result<(), String>,
        stopped: bool,
    },
    Settled(oneshot::Sender<()>),
}

impl Observation {
    fn of(event: &QueueEvent) -> Option<Self> {
        Some(match event {
            QueueEvent::Conversation(ConversationEvent::Interaction {
                chat_id,
                interaction,
            }) if !interaction.deferred => Self::Waiting(*chat_id),
            QueueEvent::Conversation(ConversationEvent::InteractionResolved {
                chat_id, ..
            }) => Self::Resumed(*chat_id),
            QueueEvent::Finished(chat, result) => Self::Finished {
                chat: *chat,
                result: result.as_ref().map(|_| ()).map_err(ToString::to_string),
                stopped: matches!(result, Err(QueueError::Stopped)),
            },
            _ => return None,
        })
    }
}

impl SchedulerService {
    /// Pass the queue's events on to `output`, noting when a run waits or finishes.
    pub fn watch(
        self: &Arc<Self>,
        mut input: mpsc::UnboundedReceiver<QueueEvent>,
        output: mpsc::UnboundedSender<QueueEvent>,
    ) {
        let (observations, mut pending) = mpsc::unbounded_channel();
        let _ = self.observations.set(observations.clone());
        tokio::spawn(async move {
            while let Some(event) = input.recv().await {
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
            Observation::Waiting(chat) => {
                let _one = self.work.lock().await;
                // Its place goes to the next run; its deadline still applies.
                if self.run_waiting(chat, true)
                    && let Err(error) = self.start_next().await
                {
                    DiagnosticEvent::new("schedules", "start_failed")
                        .detail(error_chain(&error))
                        .record();
                }
            }
            Observation::Resumed(chat) => {
                self.run_waiting(chat, false);
            }
            Observation::Finished {
                chat,
                result,
                stopped,
            } => {
                let _one = self.work.lock().await;
                if let Err(error) = self.run_finished(chat, result, stopped).await {
                    DiagnosticEvent::new("schedules", "finish_failed")
                        .chat(chat)
                        .detail(error_chain(&error))
                        .record();
                }
                drop(_one);
                // The next wake-up may have been this run's deadline.
                self.wake();
            }
            Observation::Settled(done) => {
                let _ = done.send(());
            }
        }
    }
}
