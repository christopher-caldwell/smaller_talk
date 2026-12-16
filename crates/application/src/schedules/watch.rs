use super::*;

impl SchedulerService {
    pub(crate) fn tracks(&self, turn: &Observation) -> bool {
        match turn {
            Observation::Waiting(chat)
            | Observation::Resumed(chat)
            | Observation::Finished { chat, .. } => self.state().active.contains_key(chat),
            _ => false,
        }
    }

    pub(crate) async fn observe(self: Arc<Self>, observation: Observation) {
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
                outcome,
                error,
            } => {
                let _one = self.work.lock().await;
                if let Err(error) = self.run_finished(chat, outcome, error).await {
                    DiagnosticEvent::new("schedules", "finish_failed")
                        .chat(chat)
                        .detail(error_chain(&error))
                        .record();
                }
                drop(_one);
                // The next wake-up may have been this run's deadline.
                self.wake();
            }
            _ => {}
        }
    }
}
