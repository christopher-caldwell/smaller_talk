//! Approvals the app asks for itself, in the chat whose agent called one of the app's tools.
//!
//! A provider may skip its own prompt (Claude in Full access, Codex with approvals off), so a
//! tool that must always ask cannot rely on it. The tool asks here instead: the card goes into
//! the calling chat's running turn like any provider approval, and the user's answer is taken
//! out of that turn's responses before they reach the provider.
use crate::*;
use std::{collections::HashMap, future::Future, pin::Pin, sync::Mutex, time::Duration};

/// The prefix of every interaction id the app owns, so its answers are never sent on.
const ID_PREFIX: &str = "smaller-talk-approval-";

/// How long a tool waits for the user before it is told the request was not approved.
pub const APP_APPROVAL_WAIT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Error, Eq, PartialEq)]
pub enum AppApprovalError {
    #[error("This chat has no turn running to ask the user in.")]
    NoTurn,
    #[error("The turn ended before the user answered.")]
    TurnEnded,
    #[error("The user did not answer within {} minutes.", APP_APPROVAL_WAIT.as_secs() / 60)]
    TimedOut,
}

/// What to do once the user approves a card.
type Approved = Pin<Box<dyn Future<Output = ()> + Send>>;

struct Slot {
    turn: Uuid,
    events: mpsc::WeakUnboundedSender<ExecutionEvent>,
    pending: HashMap<String, oneshot::Sender<bool>>,
}

/// One per app. Each running turn is attached for its length.
#[derive(Default)]
pub struct AppApprovals {
    turns: Mutex<HashMap<Uuid, Slot>>,
    /// Cards that outlive their turn, each with what to do if the user approves.
    offers: Mutex<HashMap<String, (Uuid, Approved)>>,
}

/// Detaches the turn when dropped; any question still open is then declined.
pub(crate) struct AttachedTurn {
    approvals: Arc<AppApprovals>,
    chat: Uuid,
    turn: Uuid,
}

impl Drop for AttachedTurn {
    fn drop(&mut self) {
        let mut turns = self.approvals.lock();
        if turns
            .get(&self.chat)
            .is_some_and(|slot| slot.turn == self.turn)
        {
            turns.remove(&self.chat);
        }
    }
}

impl AppApprovals {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Slot>> {
        self.turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `id` is one of the app's own cards.
    pub fn owns(id: &str) -> bool {
        id.starts_with(ID_PREFIX)
    }

    /// Show a card in `chat`'s running turn that stays until the user answers it, even after
    /// that turn has ended, and run `approved` only if they approve. Returns at once.
    pub fn offer(
        &self,
        chat: Uuid,
        title: impl Into<String>,
        presentation: ApprovalPresentation,
        approved: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), AppApprovalError> {
        let events = self
            .lock()
            .get(&chat)
            .and_then(|slot| slot.events.upgrade())
            .ok_or(AppApprovalError::NoTurn)?;
        let id = format!("{ID_PREFIX}{}", Uuid::new_v4());
        self.offers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.clone(), (chat, Box::pin(approved)));
        let _ = events.send(ExecutionEvent::Interaction(Interaction {
            id,
            title: title.into(),
            kind: InteractionKind::Approval(presentation),
            deferred: true,
        }));
        Ok(())
    }

    /// Route questions for `chat` into this turn's events. The sender is held weakly, so the
    /// turn still ends when the provider stops sending.
    pub(crate) fn attach(
        self: &Arc<Self>,
        chat: Uuid,
        events: &mpsc::UnboundedSender<ExecutionEvent>,
    ) -> AttachedTurn {
        let turn = Uuid::new_v4();
        self.lock().insert(
            chat,
            Slot {
                turn,
                events: events.downgrade(),
                pending: HashMap::new(),
            },
        );
        AttachedTurn {
            approvals: self.clone(),
            chat,
            turn,
        }
    }

    /// Whether a card that outlives its turn is still waiting for an answer.
    pub fn is_offer_open(&self, id: &str) -> bool {
        self.offers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }

    fn take_offer(&self, chat: Uuid, id: &str) -> Option<Approved> {
        let mut offers = self
            .offers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !offers.get(id).is_some_and(|(owner, _)| *owner == chat) {
            return None;
        }
        offers.remove(id).map(|(_, approved)| approved)
    }

    /// Consume an offer only if it still belongs to this chat.
    pub(crate) fn answer_offer(&self, chat: Uuid, response: &InteractionResponse) -> bool {
        let Some(approved) = self.take_offer(chat, &response.id) else {
            return false;
        };
        if response.approved {
            tokio::spawn(approved);
        }
        if let Some(events) = self
            .lock()
            .get(&chat)
            .and_then(|slot| slot.events.upgrade())
        {
            let _ = events.send(ExecutionEvent::InteractionResolved(response.id.clone()));
        }
        true
    }

    /// Take the user's answer if it is to one of the app's own questions.
    pub fn answer(&self, chat: Uuid, response: &InteractionResponse) -> bool {
        if !response.id.starts_with(ID_PREFIX) {
            return false;
        }
        if let Some(approved) = self.take_offer(chat, &response.id)
            && response.approved
        {
            tokio::spawn(approved);
        }
        let mut turns = self.lock();
        if let Some(slot) = turns.get_mut(&chat) {
            if let Some(reply) = slot.pending.remove(&response.id) {
                let _ = reply.send(response.approved);
            }
            if let Some(events) = slot.events.upgrade() {
                let _ = events.send(ExecutionEvent::InteractionResolved(response.id.clone()));
            }
        }
        true
    }

    /// Show an approval card in `chat`'s running turn and wait for the user's answer.
    pub async fn ask(
        &self,
        chat: Uuid,
        title: impl Into<String>,
        presentation: ApprovalPresentation,
    ) -> Result<bool, AppApprovalError> {
        self.ask_within(chat, title, presentation, APP_APPROVAL_WAIT)
            .await
    }

    pub(crate) async fn ask_within(
        &self,
        chat: Uuid,
        title: impl Into<String>,
        presentation: ApprovalPresentation,
        wait: Duration,
    ) -> Result<bool, AppApprovalError> {
        let id = format!("{ID_PREFIX}{}", Uuid::new_v4());
        let (reply, answer) = oneshot::channel();
        {
            let mut turns = self.lock();
            let slot = turns.get_mut(&chat).ok_or(AppApprovalError::NoTurn)?;
            let events = slot.events.upgrade().ok_or(AppApprovalError::NoTurn)?;
            slot.pending.insert(id.clone(), reply);
            let _ = events.send(ExecutionEvent::Interaction(Interaction {
                id: id.clone(),
                title: title.into(),
                kind: InteractionKind::Approval(presentation),
                deferred: false,
            }));
        }
        match tokio::time::timeout(wait, answer).await {
            Ok(Ok(approved)) => Ok(approved),
            Ok(Err(_)) => Err(AppApprovalError::TurnEnded),
            Err(_) => {
                let mut turns = self.lock();
                if let Some(slot) = turns.get_mut(&chat) {
                    slot.pending.remove(&id);
                    if let Some(events) = slot.events.upgrade() {
                        let _ = events.send(ExecutionEvent::InteractionResolved(id));
                    }
                }
                Err(AppApprovalError::TimedOut)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presentation() -> ApprovalPresentation {
        ApprovalPresentation {
            action: ApprovalAction::Tool,
            fields: Vec::new(),
            explanation: None,
            raw_arguments: String::new(),
            allow_label: "Allow".into(),
            linked_chat: None,
        }
    }

    fn response(id: &str, approved: bool) -> InteractionResponse {
        InteractionResponse {
            id: id.into(),
            approved,
            answers: Default::default(),
            elicitation: None,
        }
    }

    #[tokio::test]
    async fn a_question_goes_into_the_turn_and_its_answer_is_kept_from_the_provider() {
        let approvals = Arc::new(AppApprovals::default());
        let chat = Uuid::new_v4();
        let (events, mut stream) = mpsc::unbounded_channel();
        let _attached = approvals.attach(chat, &events);
        assert!(!approvals.answer(chat, &response("provider-1", true)));
        let asking = {
            let approvals = approvals.clone();
            tokio::spawn(async move { approvals.ask(chat, "Create?", presentation()).await })
        };
        let Some(ExecutionEvent::Interaction(interaction)) = stream.recv().await else {
            panic!("no card");
        };
        assert!(interaction.id.starts_with(ID_PREFIX));
        assert!(approvals.answer(chat, &response(&interaction.id, true)));
        assert_eq!(asking.await.unwrap(), Ok(true));
        assert_eq!(
            stream.recv().await,
            Some(ExecutionEvent::InteractionResolved(interaction.id))
        );
    }

    #[tokio::test]
    async fn an_offer_outlives_its_turn_and_runs_only_when_approved() {
        let approvals = Arc::new(AppApprovals::default());
        let chat = Uuid::new_v4();
        let (events, mut stream) = mpsc::unbounded_channel();
        let attached = approvals.attach(chat, &events);
        let (ran, mut done) = mpsc::unbounded_channel::<&str>();
        let mut cards = Vec::new();
        for name in ["declined", "approved"] {
            let ran = ran.clone();
            approvals
                .offer(chat, "Ask?", presentation(), async move {
                    let _ = ran.send(name);
                })
                .unwrap();
            let Some(ExecutionEvent::Interaction(card)) = stream.recv().await else {
                panic!("no card");
            };
            assert!(card.deferred && AppApprovals::owns(&card.id));
            cards.push(card.id);
        }
        // The turn is over; the cards are still there to answer.
        drop(attached);
        drop(events);
        assert!(approvals.answer(chat, &response(&cards[0], false)));
        assert!(!approvals.answer_offer(Uuid::new_v4(), &response(&cards[1], true)));
        assert!(approvals.answer_offer(chat, &response(&cards[1], true)));
        assert!(!approvals.answer_offer(chat, &response(&cards[1], true)));
        assert_eq!(done.recv().await, Some("approved"));
        assert!(done.try_recv().is_err());
    }

    #[tokio::test]
    async fn the_turn_still_ends_and_an_open_question_is_declined() {
        let approvals = Arc::new(AppApprovals::default());
        let chat = Uuid::new_v4();
        assert_eq!(
            approvals.ask(chat, "Create?", presentation()).await,
            Err(AppApprovalError::NoTurn)
        );
        let (events, mut stream) = mpsc::unbounded_channel();
        let attached = approvals.attach(chat, &events);
        let asking = {
            let approvals = approvals.clone();
            tokio::spawn(async move { approvals.ask(chat, "Create?", presentation()).await })
        };
        assert!(matches!(
            stream.recv().await,
            Some(ExecutionEvent::Interaction(_))
        ));
        drop(events);
        // Only the provider's sender kept the stream open.
        assert_eq!(stream.recv().await, None);
        drop(attached);
        assert_eq!(asking.await.unwrap(), Err(AppApprovalError::TurnEnded));
    }

    #[tokio::test]
    async fn an_unanswered_question_times_out() {
        let approvals = Arc::new(AppApprovals::default());
        let chat = Uuid::new_v4();
        let (events, mut stream) = mpsc::unbounded_channel();
        let _attached = approvals.attach(chat, &events);
        let result = approvals
            .ask_within(chat, "Create?", presentation(), Duration::from_millis(10))
            .await;
        assert_eq!(result, Err(AppApprovalError::TimedOut));
        assert!(matches!(
            stream.recv().await,
            Some(ExecutionEvent::Interaction(_))
        ));
        assert!(matches!(
            stream.recv().await,
            Some(ExecutionEvent::InteractionResolved(_))
        ));
    }
}
