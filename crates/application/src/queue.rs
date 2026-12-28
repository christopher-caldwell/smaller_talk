//! Durable delivery is independent of UI lifetime. One actor serializes claims and completion.
mod enqueue;
mod watch;
use crate::*;
use async_trait::async_trait;
pub use enqueue::*;
use std::{collections::HashMap, error::Error, sync::Arc};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;
pub(crate) use watch::Observation;
pub use watch::{WatchedQueue, watch_queue};

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("{0}")]
    Policy(String),
    #[error("Queue operation failed: {0}")]
    Source(#[source] Box<dyn Error + Send + Sync + 'static>),
    #[error("Response stopped.")]
    Stopped,
    #[error("Message queue is unavailable")]
    Unavailable,
}
#[derive(Debug, thiserror::Error)]
#[error("Could not list queued messages: {0}")]
pub struct ListQueuedIdsError(#[from] QueueError);
impl QueueError {
    fn from_source(error: impl Error + Send + Sync + 'static) -> Self {
        Self::Source(Box::new(error))
    }
}
impl From<String> for QueueError {
    fn from(value: String) -> Self {
        Self::Policy(value)
    }
}
impl From<&str> for QueueError {
    fn from(value: &str) -> Self {
        Self::Policy(value.to_owned())
    }
}

#[async_trait]
pub trait QueueQueries: Send + Sync {
    async fn queue(&self, chat: Uuid) -> Result<MessageQueue, PersistenceError>;
    /// Whether the entry is a question from another chat, which is sent as a turn of its own.
    async fn is_chat_question(&self, _entry: Uuid) -> Result<bool, PersistenceError> {
        Ok(false)
    }
}

#[async_trait]
pub trait QueueWrites: Send + Sync {
    /// Atomically move an undelivered queue draft into an empty composer draft.
    async fn edit_queued(&self, chat: Uuid, entry: Uuid)
    -> Result<Option<Draft>, PersistenceError>;
    async fn transition(
        &self,
        id: Uuid,
        from: &str,
        to: &str,
        error: Option<&str>,
    ) -> Result<bool, PersistenceError>;
    async fn remove_queued(
        &self,
        chat: Uuid,
        id: Uuid,
        delivered: bool,
    ) -> Result<(), PersistenceError>;
    async fn pause_queue(&self, chat: Uuid, reason: Option<&str>) -> Result<(), PersistenceError>;
    async fn recover_queues(&self) -> Result<(), PersistenceError>;
    /// Add text to an entry that is still waiting to be sent; false once it has left.
    async fn append_to_pending(
        &self,
        chat: Uuid,
        id: Uuid,
        text: &str,
    ) -> Result<bool, PersistenceError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnqueueInput {
    pub chat_id: Uuid,
    pub draft: Draft,
}

/// A message an agent sends to a chat. Its id is chosen first, so its origin can be saved
/// before it can be delivered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedEnqueueInput {
    pub chat_id: Uuid,
    pub id: Uuid,
    pub draft: Draft,
    /// Add the text to this entry instead, while it is still waiting to be sent.
    pub merge_into: Option<Uuid>,
    /// Whether to consume a matching draft on the Mac when the entry is committed.
    pub clear_draft: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkedEnqueueOutcome {
    Queued(Uuid),
    Merged(Uuid),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SteerQueueInput {
    pub chat_id: Uuid,
    pub entry_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditQueueInput {
    pub chat_id: Uuid,
    pub entry_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemoveQueueInput {
    pub chat_id: Uuid,
    pub entry_id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetryQueueInput {
    pub chat_id: Uuid,
    pub entry_id: Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RespondQueueInput {
    pub chat_id: Uuid,
    pub response: InteractionResponse,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteerInput {
    pub skills: Vec<SkillMention>,
    pub id: Uuid,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
}
impl SteerInput {
    pub fn text_with_files(&self) -> String {
        let mut text = self.prompt.clone();
        for file in &self.attachments {
            text.push_str(&format!(
                "\n\n[Attached file {:?}, saved at {}]",
                file.name,
                file.path.display()
            ));
        }
        text
    }
}
pub struct SteerCommand {
    pub input: SteerInput,
    pub result: oneshot::Sender<SteerOutcome>,
}
#[derive(Debug)]
pub enum SteerOutcome {
    Accepted,
    Rejected(String),
    Uncertain(String),
    NotRunning,
}

/// What the coordinator itself knows about a chat. A remote client names the attempt it saw,
/// so a late action never reaches a later turn, even one that retries the same entry.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RunState {
    pub attempt: Option<Uuid>,
    pub entry: Option<Uuid>,
    pub stopping: bool,
    pub compacting: bool,
    pub steer_available: bool,
}

impl RunState {
    pub fn busy(&self) -> bool {
        self.attempt.is_some() || self.compacting
    }
}

/// Why an action from a remote client was not applied. Nothing is paused or changed.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum RemoteQueueError {
    #[error("That response has already moved on. Refresh and try again.")]
    Stale,
    #[error("This message is no longer waiting in the queue.")]
    Gone,
    #[error("Steering is not available for this response. The message remains queued.")]
    NotSteerable,
    #[error("Message queue is unavailable")]
    Unavailable,
}

pub enum QueueEvent {
    CompactionStarted(Uuid),
    CompactionFinished(
        Uuid,
        Result<crate::CompactionOutcome, crate::CompactConversationError>,
    ),
    Snapshot(Uuid, MessageQueue),
    Started(Uuid),
    Conversation(ConversationEvent),
    /// The pending provider request was answered and forwarded.
    Answered(Uuid, String),
    Finished(Uuid, Result<(), QueueError>),
    Error(Uuid, QueueError),
}

#[derive(Clone)]
pub struct QueueCoordinator {
    commands: mpsc::UnboundedSender<(Uuid, Command)>,
}
enum Command {
    Archive(
        bool,
        oneshot::Sender<Result<smaller_talk_domain::Chat, crate::ArchiveChatError>>,
    ),
    Compact(oneshot::Sender<Result<(), crate::CompactError>>),
    Compacted(Result<crate::CompactionOutcome, crate::CompactConversationError>),
    Edit(Uuid, oneshot::Sender<Result<Draft, QueueError>>),
    EnqueueUser {
        entry: QueuedMessage,
        clear_draft: bool,
        question: Option<String>,
        reply: oneshot::Sender<Result<(), EnqueueError>>,
    },
    EnqueueLinked(
        LinkedEnqueueInput,
        oneshot::Sender<Result<LinkedEnqueueOutcome, EnqueueError>>,
    ),
    EnqueueFollowUp(Uuid, Draft, oneshot::Sender<Result<bool, EnqueueError>>),
    Delete(oneshot::Sender<Result<(), crate::DeleteChatError>>),
    Refresh,
    Ids(oneshot::Sender<Result<Vec<Uuid>, ListQueuedIdsError>>),
    Resume,
    Remove(Uuid),
    Retry(Uuid),
    Steer(Uuid, Option<String>),
    Stop(Uuid),
    StopChat,
    Respond(InteractionResponse),
    State(oneshot::Sender<RunState>),
    StopAttempt(Uuid, oneshot::Sender<Result<(), RemoteQueueError>>),
    SteerAttempt(Uuid, Uuid, oneshot::Sender<Result<(), RemoteQueueError>>),
    RespondAttempt(
        Uuid,
        InteractionResponse,
        oneshot::Sender<Result<(), RemoteQueueError>>,
    ),
    Take(Uuid, oneshot::Sender<Result<Draft, RemoteQueueError>>),
    Event(ConversationEvent),
    Finished(Result<(), QueueError>),
    SteeringResult(Uuid, SteerOutcome),
}
struct Running {
    attempt: Uuid,
    entry: Uuid,
    stop: Option<oneshot::Sender<()>>,
    entry_delivered: bool,
    controls: mpsc::UnboundedSender<SteerCommand>,
    responses: mpsc::UnboundedSender<InteractionResponse>,
    waiting: bool,
    pending_request: Option<String>,
    deferred_question: Option<String>,
    has_steered: bool,
    steering_available: bool,
    /// The chat is deleted once this turn has ended.
    delete: Option<oneshot::Sender<Result<(), crate::DeleteChatError>>>,
}
struct Coordinator<U: UnitOfWork> {
    enqueuer: Arc<EnqueueService<U>>,
    queries: Arc<dyn QueueQueries>,
    writes: Arc<dyn QueueWrites>,
    service: Arc<ConversationService>,
    sender: mpsc::UnboundedSender<(Uuid, Command)>,
    output: mpsc::UnboundedSender<QueueEvent>,
    running: HashMap<Uuid, Running>,
    compacting: std::collections::HashSet<Uuid>,
    /// Each chat's waiting entry that shows the provider's own follow-up to background work.
    /// Kept in memory: after a restart the process that started the follow-up is gone.
    follow_ups: HashMap<Uuid, Uuid>,
}
impl QueueCoordinator {
    /// Call once after startup recovery, while inside the application's runtime.
    pub fn start<U: UnitOfWork + 'static>(
        queries: Arc<dyn QueueQueries>,
        writes: Arc<dyn QueueWrites>,
        enqueuer: Arc<EnqueueService<U>>,
        service: Arc<ConversationService>,
        output: mpsc::UnboundedSender<QueueEvent>,
    ) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(
            Coordinator {
                enqueuer,
                queries,
                writes,
                service,
                sender: sender.clone(),
                output,
                running: HashMap::new(),
                compacting: Default::default(),
                follow_ups: HashMap::new(),
            }
            .run(receiver),
        );
        Self { commands: sender }
    }
    pub async fn enqueue(&self, input: EnqueueInput) -> Result<(), EnqueueError> {
        self.enqueue_user(input, Uuid::new_v4(), true, None).await
    }
    /// Save a user submission and try live delivery when it answers this turn's question.
    pub async fn enqueue_user(
        &self,
        input: EnqueueInput,
        id: Uuid,
        clear_draft: bool,
        question: Option<String>,
    ) -> Result<(), EnqueueError> {
        let EnqueueInput {
            chat_id: chat,
            draft,
        } = input;
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((
                chat,
                Command::EnqueueUser {
                    entry: QueuedMessage {
                        id,
                        chat_id: chat,
                        draft,
                        state: "pending".into(),
                        error: None,
                    },
                    clear_draft,
                    question,
                    reply: tx,
                },
            ))
            .map_err(|_| EnqueueError::Unavailable)?;
        rx.await.map_err(|_| EnqueueError::Unavailable)?
    }
    /// Queue a message written by an agent, or add it to a waiting entry.
    pub async fn enqueue_linked(
        &self,
        input: LinkedEnqueueInput,
    ) -> Result<LinkedEnqueueOutcome, EnqueueError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((input.chat_id, Command::EnqueueLinked(input, tx)))
            .map_err(|_| EnqueueError::Unavailable)?;
        rx.await.map_err(|_| EnqueueError::Unavailable)?
    }
    /// Queue the entry that shows the turn the provider started by itself when background work
    /// ended. Returns false when one is already waiting, since it will show that turn too.
    pub async fn enqueue_follow_up(
        &self,
        chat: Uuid,
        id: Uuid,
        draft: Draft,
    ) -> Result<bool, EnqueueError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((chat, Command::EnqueueFollowUp(id, draft, tx)))
            .map_err(|_| EnqueueError::Unavailable)?;
        rx.await.map_err(|_| EnqueueError::Unavailable)?
    }
    /// Stop the chat's running turn, wait for it to end, then delete the chat.
    pub async fn delete_chat(&self, chat: Uuid) -> Result<(), crate::DeleteChatError> {
        let (tx, rx) = oneshot::channel();
        let unavailable = || {
            crate::DeleteChatError::Storage(PersistenceError::new(std::io::Error::other(
                "the message coordinator is unavailable",
            )))
        };
        self.commands
            .send((chat, Command::Delete(tx)))
            .map_err(|_| unavailable())?;
        rx.await.map_err(|_| unavailable())?
    }
    pub async fn queued_ids(&self, chat: Uuid) -> Result<Vec<Uuid>, ListQueuedIdsError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((chat, Command::Ids(tx)))
            .map_err(|_| QueueError::Unavailable)?;
        rx.await.map_err(|_| QueueError::Unavailable)?
    }
    pub async fn set_archived(
        &self,
        chat: Uuid,
        archived: bool,
    ) -> Result<smaller_talk_domain::Chat, crate::ArchiveChatError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((chat, Command::Archive(archived, tx)))
            .map_err(|_| crate::ArchiveChatError::Busy)?;
        rx.await.map_err(|_| crate::ArchiveChatError::Busy)?
    }
    pub async fn compact(&self, chat: Uuid) -> Result<(), crate::CompactError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((chat, Command::Compact(tx)))
            .map_err(|_| crate::CompactError::Unavailable)?;
        rx.await.map_err(|_| crate::CompactError::Unavailable)?
    }
    pub fn refresh(&self, chat: Uuid) {
        let _ = self.commands.send((chat, Command::Refresh));
    }
    pub fn resume(&self, chat: Uuid) {
        let _ = self.commands.send((chat, Command::Resume));
    }
    pub async fn edit(&self, input: EditQueueInput) -> Result<Draft, QueueError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((input.chat_id, Command::Edit(input.entry_id, tx)))
            .map_err(|_| QueueError::Unavailable)?;
        rx.await.map_err(|_| QueueError::Unavailable)?
    }
    pub fn remove(&self, input: RemoveQueueInput) {
        let _ = self
            .commands
            .send((input.chat_id, Command::Remove(input.entry_id)));
    }
    pub fn retry(&self, input: RetryQueueInput) {
        let _ = self
            .commands
            .send((input.chat_id, Command::Retry(input.entry_id)));
    }
    pub fn steer(&self, input: SteerQueueInput) {
        let _ = self
            .commands
            .send((input.chat_id, Command::Steer(input.entry_id, None)));
    }
    pub fn stop(&self, chat: Uuid, entry: Uuid) {
        let _ = self.commands.send((chat, Command::Stop(entry)));
    }
    /// Stop whatever turn the chat is running, such as a scheduled run at its deadline.
    pub fn stop_chat(&self, chat: Uuid) {
        let _ = self.commands.send((chat, Command::StopChat));
    }
    async fn ask<T>(
        &self,
        chat: Uuid,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, RemoteQueueError> {
        let (tx, rx) = oneshot::channel();
        self.commands
            .send((chat, command(tx)))
            .map_err(|_| RemoteQueueError::Unavailable)?;
        rx.await.map_err(|_| RemoteQueueError::Unavailable)
    }
    pub async fn run_state(&self, chat: Uuid) -> Result<RunState, RemoteQueueError> {
        self.ask(chat, Command::State).await
    }
    /// Stop the named attempt and no other.
    pub async fn stop_attempt(&self, chat: Uuid, attempt: Uuid) -> Result<(), RemoteQueueError> {
        self.ask(chat, |reply| Command::StopAttempt(attempt, reply))
            .await?
    }
    pub async fn steer_attempt(
        &self,
        chat: Uuid,
        attempt: Uuid,
        entry: Uuid,
    ) -> Result<(), RemoteQueueError> {
        self.ask(chat, |reply| Command::SteerAttempt(attempt, entry, reply))
            .await?
    }
    /// Answer the request the named attempt is waiting on, exactly once.
    pub async fn respond_attempt(
        &self,
        chat: Uuid,
        attempt: Uuid,
        response: InteractionResponse,
    ) -> Result<(), RemoteQueueError> {
        self.ask(chat, |reply| {
            Command::RespondAttempt(attempt, response, reply)
        })
        .await?
    }
    /// Remove a waiting entry and hand its content to the caller to edit.
    pub async fn take(&self, chat: Uuid, entry: Uuid) -> Result<Draft, RemoteQueueError> {
        self.ask(chat, |reply| Command::Take(entry, reply)).await?
    }
    pub fn respond(&self, input: RespondQueueInput) {
        let _ = self
            .commands
            .send((input.chat_id, Command::Respond(input.response)));
    }
}
impl<U: UnitOfWork + 'static> Coordinator<U> {
    async fn publish(&self, chat: Uuid) -> Result<(), QueueError> {
        let mut queue = self
            .queries
            .queue(chat)
            .await
            .map_err(QueueError::from_source)?;
        let running = self.running.get(&chat);
        queue.active_entry = running.filter(|r| r.stop.is_some()).map(|r| r.entry);
        queue.steer_available =
            running.is_some_and(|r| r.stop.is_some() && r.steering_available && !r.waiting);
        if let Some(run) = self.running.get(&chat)
            && run.entry_delivered
        {
            queue.entries.retain(|e| e.id != run.entry);
        }
        for entry in &mut queue.entries {
            entry.draft.text = entry.draft.text.chars().take(160).collect();
        }
        let _ = self.output.send(QueueEvent::Snapshot(chat, queue));
        Ok(())
    }
    async fn pump(&mut self, chat: Uuid) -> Result<(), QueueError> {
        if self.running.contains_key(&chat) || self.compacting.contains(&chat) {
            return Ok(());
        }
        let queue = self
            .queries
            .queue(chat)
            .await
            .map_err(QueueError::from_source)?;
        if queue.paused.is_some() {
            return Ok(());
        }
        let queued = queue.entries.len();
        let Some(entry) = queue.entries.into_iter().next() else {
            return Ok(());
        };
        if entry.state != "pending" {
            return Ok(());
        }
        if !self
            .writes
            .transition(entry.id, "pending", "dispatching", None)
            .await
            .map_err(QueueError::from_source)?
        {
            return Ok(());
        }
        let (controls, control_rx) = mpsc::unbounded_channel();
        let (responses, response_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = oneshot::channel();
        self.running.insert(
            chat,
            Running {
                attempt: Uuid::new_v4(),
                entry: entry.id,
                stop: Some(stop),
                entry_delivered: false,
                controls,
                responses,
                waiting: false,
                pending_request: None,
                deferred_question: None,
                has_steered: false,
                steering_available: false,
                delete: None,
            },
        );
        let _ = self.output.send(QueueEvent::Started(chat));
        DiagnosticEvent::new("queue", "entry_dispatched")
            .chat(chat)
            .fact("entry", entry.id.to_string())
            .fact("queued", queued)
            .record();
        let service = self.service.clone();
        let sender = self.sender.clone();
        let follow_up = self.follow_ups.get(&chat) == Some(&entry.id);
        if follow_up {
            self.follow_ups.remove(&chat);
        }
        tokio::spawn(async move {
            let (events, mut rx) = mpsc::unbounded_channel();
            let relay = sender.clone();
            let forwarding = tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    let _ = relay.send((chat, Command::Event(event)));
                }
            });
            let result = service
                .send_queued_turn(
                    SendTurnInput {
                        follow_up,
                        chat_id: chat,
                        skills: entry.draft.skills,
                        prompt: entry.draft.text,
                        attachments: entry.draft.attachments,
                        retry_of: None,
                    },
                    entry.id,
                    events,
                    response_rx,
                    control_rx,
                    stop_rx,
                )
                .await
                .map_err(|error| match error {
                    SendMessageError::Stopped => QueueError::Stopped,
                    error => QueueError::from_source(error),
                });
            let _ = forwarding.await;
            let _ = sender.send((chat, Command::Finished(result)));
        });
        self.publish(chat).await?;
        Ok(())
    }
    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<(Uuid, Command)>) {
        while let Some((chat, command)) = commands.recv().await {
            if let Err(error) = self.handle(chat, command).await {
                let reason = error.to_string();
                let _ = self.writes.pause_queue(chat, Some(&reason)).await;
                let _ = self.publish(chat).await;
                let _ = self.output.send(QueueEvent::Error(chat, error));
            }
        }
    }
    async fn handle(&mut self, chat: Uuid, command: Command) -> Result<(), QueueError> {
        match command {
            Command::Archive(archived, reply) => {
                let queued = if archived {
                    match self.queries.queue(chat).await {
                        Ok(queue) => !queue.entries.is_empty(),
                        Err(error) => {
                            let _ = reply.send(Err(crate::ArchiveChatError::Storage(error)));
                            return Ok(());
                        }
                    }
                } else {
                    false
                };
                let result = if archived
                    && (queued
                        || self.running.contains_key(&chat)
                        || self.compacting.contains(&chat))
                {
                    Err(crate::ArchiveChatError::Busy)
                } else {
                    self.service.set_archived(chat, archived).await
                };
                let _ = reply.send(result);
            }
            Command::Compact(reply) => {
                let queue = match self.queries.queue(chat).await {
                    Ok(queue) => queue,
                    Err(error) => {
                        let _ = reply.send(Err(crate::CompactError::Storage(error)));
                        return Ok(());
                    }
                };
                if self.running.contains_key(&chat)
                    || self.compacting.contains(&chat)
                    || !queue.entries.is_empty()
                {
                    let _ = reply.send(Err(crate::CompactError::Busy));
                } else {
                    self.compacting.insert(chat);
                    let _ = self.output.send(QueueEvent::CompactionStarted(chat));
                    let service = self.service.clone();
                    let sender = self.sender.clone();
                    tokio::spawn(async move {
                        let result = service.compact_conversation(chat).await;
                        let _ = sender.send((chat, Command::Compacted(result)));
                    });
                    let _ = reply.send(Ok(()));
                }
            }
            Command::Compacted(result) => {
                self.compacting.remove(&chat);
                if let Err(error) = &result {
                    self.writes
                        .pause_queue(chat, Some(&error.to_string()))
                        .await
                        .map_err(QueueError::from_source)?;
                }
                let succeeded = result.is_ok();
                let _ = self
                    .output
                    .send(QueueEvent::CompactionFinished(chat, result));
                self.publish(chat).await?;
                if succeeded {
                    self.pump(chat).await?;
                }
            }
            Command::EnqueueUser {
                entry,
                clear_draft,
                question,
                reply,
            } => {
                let result = self
                    .enqueuer
                    .enqueue_with_draft_policy(&entry, clear_draft)
                    .await;
                let saved = result.is_ok();
                let _ = reply.send(result);
                if saved {
                    if let Some(question) = question {
                        let _ = self
                            .output
                            .send(QueueEvent::Answered(chat, question.clone()));
                        Box::pin(self.handle(chat, Command::Steer(entry.id, Some(question))))
                            .await?;
                    }
                    self.publish(chat).await?;
                    self.pump(chat).await?;
                }
            }
            Command::EnqueueLinked(input, reply) => {
                if let Some(target) = input.merge_into
                    && !self
                        .running
                        .get(&chat)
                        .is_some_and(|run| run.entry == target)
                    && self
                        .writes
                        .append_to_pending(chat, target, &format!("\n\n{}", input.draft.text))
                        .await
                        .map_err(QueueError::from_source)?
                {
                    let _ = reply.send(Ok(LinkedEnqueueOutcome::Merged(target)));
                    self.publish(chat).await?;
                    return Ok(());
                }
                let result = self
                    .enqueuer
                    .enqueue_with_draft_policy(
                        &QueuedMessage {
                            id: input.id,
                            chat_id: chat,
                            draft: input.draft,
                            state: "pending".into(),
                            error: None,
                        },
                        input.clear_draft,
                    )
                    .await
                    .map(|()| LinkedEnqueueOutcome::Queued(input.id));
                let saved = result.is_ok();
                let _ = reply.send(result);
                if saved {
                    self.publish(chat).await?;
                    self.pump(chat).await?;
                }
            }
            Command::EnqueueFollowUp(id, draft, reply) => {
                let waiting = match self.follow_ups.get(&chat) {
                    Some(entry) => self
                        .queries
                        .queue(chat)
                        .await
                        .map_err(QueueError::from_source)?
                        .entries
                        .iter()
                        .any(|e| e.id == *entry && e.state == "pending"),
                    None => false,
                };
                if waiting {
                    let _ = reply.send(Ok(false));
                    return Ok(());
                }
                let result = self
                    .enqueuer
                    .enqueue(&QueuedMessage {
                        id,
                        chat_id: chat,
                        draft,
                        state: "pending".into(),
                        error: None,
                    })
                    .await
                    .map(|()| true);
                let saved = result.is_ok();
                let _ = reply.send(result);
                if saved {
                    self.follow_ups.insert(chat, id);
                    self.publish(chat).await?;
                    self.pump(chat).await?;
                }
            }
            Command::Delete(reply) => {
                if let Some(run) = self.running.get_mut(&chat) {
                    if let Some(stop) = run.stop.take() {
                        let _ = stop.send(());
                    }
                    run.delete = Some(reply);
                } else {
                    let _ = reply.send(self.service.delete_chat(chat).await);
                }
            }
            Command::Ids(reply) => {
                let result = self
                    .queries
                    .queue(chat)
                    .await
                    .map(|q| q.entries.into_iter().map(|e| e.id).collect())
                    .map_err(QueueError::from_source)
                    .map_err(ListQueuedIdsError::from);
                let _ = reply.send(result);
            }
            Command::Refresh => self.publish(chat).await?,
            Command::Resume => {
                DiagnosticEvent::new("queue", "resumed").chat(chat).record();
                let queue = self
                    .queries
                    .queue(chat)
                    .await
                    .map_err(QueueError::from_source)?;
                if queue.entries.iter().any(|e| e.state == "uncertain") {
                    return Err(
                        "Review uncertain entries and choose Retry or Remove before resuming."
                            .into(),
                    );
                }
                for entry in queue.entries.iter().filter(|e| e.state == "failed") {
                    self.writes
                        .transition(entry.id, "failed", "pending", None)
                        .await
                        .map_err(QueueError::from_source)?;
                }
                self.writes
                    .pause_queue(chat, None)
                    .await
                    .map_err(QueueError::from_source)?;
                self.publish(chat).await?;
                self.pump(chat).await?;
            }
            Command::Edit(id, reply) => {
                let result = self.writes.edit_queued(chat,id).await.map_err(QueueError::from_source).and_then(|d| d.ok_or_else(|| QueueError::Policy("The entry is sending, or the composer already has a draft. Save or clear that draft first.".into())));
                let _ = reply.send(result);
                self.publish(chat).await?;
            }
            Command::Remove(id) => {
                self.writes
                    .remove_queued(chat, id, false)
                    .await
                    .map_err(QueueError::from_source)?;
                self.publish(chat).await?;
            }
            Command::Retry(id) => {
                if !self
                    .queries
                    .queue(chat)
                    .await
                    .map_err(QueueError::from_source)?
                    .entries
                    .iter()
                    .any(|e| e.id == id && e.state == "uncertain")
                {
                    return Ok(());
                }
                self.writes
                    .transition(id, "uncertain", "pending", None)
                    .await
                    .map_err(QueueError::from_source)?;
                self.publish(chat).await?;
            }
            Command::Stop(entry) => {
                if let Some(run) = self.running.get_mut(&chat)
                    && run.entry == entry
                    && let Some(stop) = run.stop.take()
                {
                    let _ = stop.send(());
                    self.publish(chat).await?;
                }
            }
            Command::StopChat => {
                if let Some(run) = self.running.get_mut(&chat)
                    && let Some(stop) = run.stop.take()
                {
                    let _ = stop.send(());
                    self.publish(chat).await?;
                }
            }
            Command::Respond(response) => {
                if let Some(run) = self.running.get_mut(&chat)
                    && run.stop.is_some()
                {
                    if run.pending_request.as_deref() != Some(response.id.as_str()) {
                        return Err("This is not the pending provider request.".into());
                    }
                    let id = response.id.clone();
                    run.responses
                        .send(response)
                        .map_err(|_| "The provider is no longer waiting".to_string())?;
                    run.waiting = false;
                    run.pending_request = None;
                    let _ = self.output.send(QueueEvent::Answered(chat, id));
                }
                self.publish(chat).await?;
            }
            Command::State(reply) => {
                let run = self.running.get(&chat);
                let _ = reply.send(RunState {
                    attempt: run.map(|r| r.attempt),
                    entry: run.map(|r| r.entry),
                    stopping: run.is_some_and(|r| r.stop.is_none()),
                    compacting: self.compacting.contains(&chat),
                    steer_available: run
                        .is_some_and(|r| r.stop.is_some() && r.steering_available && !r.waiting),
                });
            }
            Command::StopAttempt(attempt, reply) => {
                let stop = self
                    .running
                    .get_mut(&chat)
                    .filter(|run| run.attempt == attempt)
                    .and_then(|run| run.stop.take());
                let Some(stop) = stop else {
                    let _ = reply.send(Err(RemoteQueueError::Stale));
                    return Ok(());
                };
                let _ = stop.send(());
                let _ = reply.send(Ok(()));
                self.publish(chat).await?;
            }
            Command::SteerAttempt(attempt, id, reply) => {
                let steerable = self.running.get(&chat).is_some_and(|run| {
                    run.attempt == attempt
                        && run.stop.is_some()
                        && run.steering_available
                        && !run.waiting
                }) && self.follow_ups.get(&chat) != Some(&id);
                if !steerable {
                    let _ = reply.send(Err(RemoteQueueError::NotSteerable));
                    return Ok(());
                }
                let queue = self
                    .queries
                    .queue(chat)
                    .await
                    .map_err(QueueError::from_source)?;
                if queue.paused.is_some()
                    || !queue
                        .entries
                        .iter()
                        .any(|e| e.id == id && e.state == "pending")
                {
                    let _ = reply.send(Err(RemoteQueueError::Gone));
                    return Ok(());
                }
                let _ = reply.send(Ok(()));
                return Box::pin(self.handle(chat, Command::Steer(id, None))).await;
            }
            Command::RespondAttempt(attempt, response, reply) => {
                let run = self.running.get_mut(&chat).filter(|run| {
                    run.attempt == attempt
                        && run.stop.is_some()
                        && run.pending_request.as_deref() == Some(response.id.as_str())
                });
                let id = response.id.clone();
                let sent = run.is_some_and(|run| {
                    let sent = run.responses.send(response).is_ok();
                    if sent {
                        run.waiting = false;
                        run.pending_request = None;
                    }
                    sent
                });
                if !sent {
                    let _ = reply.send(Err(RemoteQueueError::Stale));
                    return Ok(());
                }
                let _ = self.output.send(QueueEvent::Answered(chat, id));
                let _ = reply.send(Ok(()));
                self.publish(chat).await?;
            }
            Command::Take(id, reply) => {
                let queue = self
                    .queries
                    .queue(chat)
                    .await
                    .map_err(QueueError::from_source)?;
                let running = self.running.get(&chat).map(|run| run.entry);
                let entry = queue.entries.into_iter().find(|e| {
                    e.id == id
                        && running != Some(id)
                        && matches!(e.state.as_str(), "pending" | "failed" | "uncertain")
                });
                let Some(entry) = entry else {
                    let _ = reply.send(Err(RemoteQueueError::Gone));
                    return Ok(());
                };
                self.writes
                    .remove_queued(chat, id, false)
                    .await
                    .map_err(QueueError::from_source)?;
                let _ = reply.send(Ok(entry.draft));
                self.publish(chat).await?;
            }
            Command::Event(event) => {
                if let ConversationEvent::SteeringAvailable { available, .. } = &event {
                    if let Some(run) = self.running.get_mut(&chat) {
                        run.steering_available = *available;
                    }
                    self.publish(chat).await?;
                }
                if let ConversationEvent::Interaction { interaction, .. } = &event
                    && let Some(run) = self.running.get_mut(&chat)
                {
                    if !interaction.deferred {
                        run.waiting = true;
                        run.pending_request = Some(interaction.id.clone());
                        run.deferred_question = None;
                    } else if matches!(&interaction.kind, InteractionKind::Questions(_)) {
                        run.deferred_question = Some(interaction.id.clone());
                    }
                }
                if let ConversationEvent::InteractionResolved { id, .. } = &event
                    && let Some(run) = self.running.get_mut(&chat)
                    && run.pending_request.as_deref() == Some(id.as_str())
                {
                    run.waiting = false;
                    run.pending_request = None;
                }
                if matches!(
                    event,
                    ConversationEvent::Interaction { .. }
                        | ConversationEvent::InteractionResolved { .. }
                ) {
                    self.publish(chat).await?;
                }
                let mut queue_changed = false;
                if let ConversationEvent::UserMessage(message) = &event {
                    if let Some(run) = self.running.get_mut(&chat) {
                        run.deferred_question = None;
                        if run.entry == message.id {
                            run.entry_delivered = true;
                            queue_changed = true;
                        }
                    }
                    let queue = self
                        .queries
                        .queue(chat)
                        .await
                        .map_err(QueueError::from_source)?;
                    if queue.entries.iter().any(|e| {
                        e.id == message.id && matches!(e.state.as_str(), "steering" | "uncertain")
                    }) {
                        self.writes
                            .remove_queued(chat, message.id, true)
                            .await
                            .map_err(QueueError::from_source)?;
                        if let Some(run) = self.running.get_mut(&chat) {
                            run.has_steered = true;
                        }
                        queue_changed = true;
                    }
                }
                let _ = self.output.send(QueueEvent::Conversation(event));
                if queue_changed {
                    self.publish(chat).await?;
                }
            }
            Command::Finished(result) => {
                let mut deleting = None;
                if let Some(mut run) = self.running.remove(&chat) {
                    deleting = run.delete.take();
                    let stopped = matches!(&result, Err(QueueError::Stopped));
                    let mut finished = DiagnosticEvent::new("queue", "entry_finished")
                        .chat(chat)
                        .fact("entry", run.entry.to_string())
                        .fact("ok", result.is_ok())
                        .fact("stopped", stopped)
                        .fact("delivered", run.entry_delivered)
                        .fact("steered", run.has_steered);
                    if let Err(error) = &result {
                        finished = finished.detail(error_chain(error));
                    }
                    finished.record();
                    if result.is_ok() || run.has_steered || (stopped && run.entry_delivered) {
                        self.writes
                            .remove_queued(chat, run.entry, true)
                            .await
                            .map_err(QueueError::from_source)?;
                    } else {
                        let result_error = result.as_ref().err().map(ToString::to_string);
                        self.writes
                            .transition(run.entry, "dispatching", "failed", result_error.as_deref())
                            .await
                            .map_err(QueueError::from_source)?;
                        let reason = result_error.as_deref().unwrap_or(
                            "The previous response failed. Review it, then Resume to retry.",
                        );
                        self.writes
                            .pause_queue(chat, Some(reason))
                            .await
                            .map_err(QueueError::from_source)?;
                    }
                    let queue = self
                        .queries
                        .queue(chat)
                        .await
                        .map_err(QueueError::from_source)?;
                    if stopped && run.entry_delivered && !queue.entries.is_empty() {
                        self.writes
                            .pause_queue(
                                chat,
                                Some("Response stopped. Resume to send queued messages."),
                            )
                            .await
                            .map_err(QueueError::from_source)?;
                    } else if !stopped && run.has_steered && result.is_err() {
                        self.writes
                            .pause_queue(chat, Some("The previous response failed. Review the conversation before resuming."))
                            .await
                            .map_err(QueueError::from_source)?;
                    }
                    for entry in queue.entries.iter().filter(|e| e.state == "steering") {
                        self.writes.transition(entry.id, "steering", "uncertain", Some("Provider delivery could not be confirmed. Check the conversation before Retry or Remove.")).await.map_err(QueueError::from_source)?;
                        self.writes
                            .pause_queue(chat, Some("A steered message has uncertain delivery."))
                            .await
                            .map_err(QueueError::from_source)?;
                    }
                }
                let _ = self.output.send(QueueEvent::Finished(chat, result));
                if let Some(reply) = deleting {
                    let _ = reply.send(self.service.delete_chat(chat).await);
                    return Ok(());
                }
                self.publish(chat).await?;
                self.pump(chat).await?;
            }
            Command::Steer(id, question) => {
                let automatic = question.is_some();
                if let Some(question) = question.as_deref() {
                    let Some(run) = self.running.get_mut(&chat) else {
                        return Ok(());
                    };
                    if run.deferred_question.as_deref() != Some(question) {
                        return Ok(());
                    }
                    run.deferred_question = None;
                    if run.stop.is_none() || run.waiting || !run.steering_available {
                        return Ok(());
                    }
                }
                self.service
                    .check_provider_enabled(chat)
                    .await
                    .map_err(QueueError::from_source)?;
                let Some(run) = self.running.get(&chat) else {
                    return Ok(());
                };
                if run.stop.is_none() {
                    return Ok(());
                }
                if run.waiting {
                    return Err("Answer the pending request before steering.".into());
                }
                if !run.steering_available {
                    return Err("This provider could not verify steering support. The message remains queued.".into());
                }
                if self.follow_ups.get(&chat) == Some(&id) {
                    return Err(
                        "Claude's reply to finished background work shows once this turn ends."
                            .into(),
                    );
                }
                if self
                    .queries
                    .is_chat_question(id)
                    .await
                    .map_err(QueueError::from_source)?
                {
                    // Reported without pausing: the queue still sends it in its turn.
                    let error = "A question from another chat is sent as its own turn.";
                    let _ = self.output.send(QueueEvent::Error(chat, error.into()));
                    return Ok(());
                }
                let queue = self
                    .queries
                    .queue(chat)
                    .await
                    .map_err(QueueError::from_source)?;
                if queue.paused.is_some() {
                    if automatic {
                        return Ok(());
                    }
                    return Err("Resume the queue before steering.".into());
                }
                let Some(entry) = queue
                    .entries
                    .into_iter()
                    .find(|e| e.id == id && e.state == "pending")
                else {
                    return Ok(());
                };
                if let Err(error) = self
                    .service
                    .validate_queued_skills(chat, &entry.draft)
                    .await
                {
                    self.writes
                        .pause_queue(chat, Some(&error.to_string()))
                        .await
                        .map_err(QueueError::from_source)?;
                    self.publish(chat).await?;
                    return Ok(());
                }
                if !self
                    .writes
                    .transition(id, "pending", "steering", None)
                    .await
                    .map_err(QueueError::from_source)?
                {
                    return Ok(());
                }
                let (tx, rx) = oneshot::channel();
                let input = SteerInput {
                    id,
                    skills: entry.draft.skills,
                    prompt: entry.draft.text,
                    attachments: entry.draft.attachments,
                };
                if run
                    .controls
                    .send(SteerCommand { input, result: tx })
                    .is_err()
                {
                    self.writes
                        .transition(id, "steering", "pending", None)
                        .await
                        .map_err(QueueError::from_source)?;
                    return Ok(());
                }
                let sender = self.sender.clone();
                tokio::spawn(async move {
                    let result = tokio::time::timeout(std::time::Duration::from_secs(30), rx).await;
                    let outcome = match result {
                        // A definitive rejection leaves the answer safe to send in a new turn.
                        Ok(Ok(SteerOutcome::Rejected(_))) if automatic => SteerOutcome::NotRunning,
                        Ok(Ok(result)) => result,
                        _ => SteerOutcome::Uncertain("Provider did not confirm delivery. Check the conversation before Retry or Remove.".into()),
                    };
                    let _ = sender.send((chat, Command::SteeringResult(id, outcome)));
                });
                if !automatic {
                    self.publish(chat).await?;
                }
            }
            Command::SteeringResult(id, outcome) => {
                match outcome {
                    SteerOutcome::Accepted => {} // Removal follows persistence of the UserMessage event.
                    SteerOutcome::NotRunning => {
                        let queue = self
                            .queries
                            .queue(chat)
                            .await
                            .map_err(QueueError::from_source)?;
                        if queue
                            .entries
                            .iter()
                            .any(|e| e.id == id && e.state == "uncertain")
                        {
                            self.writes
                                .transition(id, "uncertain", "pending", None)
                                .await
                                .map_err(QueueError::from_source)?;
                            if queue.paused.as_deref()
                                == Some("A steered message has uncertain delivery.")
                            {
                                self.writes
                                    .pause_queue(chat, None)
                                    .await
                                    .map_err(QueueError::from_source)?;
                            }
                        }
                        self.writes
                            .transition(id, "steering", "pending", None)
                            .await
                            .map_err(QueueError::from_source)?;
                    }
                    SteerOutcome::Rejected(error) => {
                        self.writes
                            .pause_queue(chat, Some(&error))
                            .await
                            .map_err(QueueError::from_source)?;
                        self.writes
                            .transition(id, "steering", "pending", Some(&error))
                            .await
                            .map_err(QueueError::from_source)?;
                        let _ = self.output.send(QueueEvent::Error(chat, error.into()));
                    }
                    SteerOutcome::Uncertain(error) => {
                        if self
                            .writes
                            .transition(id, "steering", "uncertain", Some(&error))
                            .await
                            .map_err(QueueError::from_source)?
                        {
                            self.writes
                                .pause_queue(chat, Some(&error))
                                .await
                                .map_err(QueueError::from_source)?;
                        }
                    }
                }
                self.publish(chat).await?;
                self.pump(chat).await?;
            }
        }
        Ok(())
    }
}
