//! A read-only view of chats for a second screen. It keeps only what storage does not have yet
//! (the response being written and the cards waiting for an answer) and reads the rest.
use crate::*;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

/// The most of one unsaved response kept for readers. The Mac still has all of it.
pub const MAX_LIVE_TEXT: usize = 256 * 1024;
/// The most cards that outlive their turn kept for one chat.
const MAX_OFFERS: usize = 8;
/// Characters of each message sent with a page; the rest is read by message id.
pub const PREVIEW_CHARS: usize = 16 * 1024;
pub const PAGE_ROWS: usize = 30;
const PAGE_BYTES: usize = 192 * 1024;
const MAX_LISTED_CHATS: usize = 500;

/// Where a page of history ends; older messages sort before it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryCursor {
    pub created_at_ms: i64,
    pub id: Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessagePreview {
    pub id: Uuid,
    pub role: MessageRole,
    pub text: String,
    pub truncated: bool,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedChat {
    pub id: Uuid,
    pub title: String,
    pub project: Option<Uuid>,
    pub parent: Option<Uuid>,
    pub updated_at_ms: i64,
    pub queued: u64,
    pub paused: bool,
    pub last_reply: Option<Uuid>,
}

#[async_trait::async_trait]
pub trait MonitorQueries: Send + Sync {
    /// Unarchived chats ordered by most recent message, or creation for an empty chat.
    async fn listed_chats(&self, limit: usize) -> Result<Vec<ListedChat>, PersistenceError>;
    /// The chat's row, or `None` when it is deleted or archived.
    async fn listed_chat(&self, chat: Uuid) -> Result<Option<ListedChat>, PersistenceError>;
    /// Messages older than `before`, newest first, each cut to `preview_chars`.
    async fn message_previews(
        &self,
        chat: Uuid,
        before: Option<HistoryCursor>,
        limit: usize,
        preview_chars: usize,
    ) -> Result<Vec<MessagePreview>, PersistenceError>;
    /// Up to `chars` characters of one message of this chat, starting at character `offset`,
    /// and whether more follows.
    async fn message_chunk(
        &self,
        chat: Uuid,
        message: Uuid,
        offset: usize,
        chars: usize,
    ) -> Result<Option<(String, bool)>, PersistenceError>;
}

/// A number that changes after any committed write to storage.
#[async_trait::async_trait]
pub trait ChangeFeed: Send + Sync {
    async fn version(&self) -> Result<i64, PersistenceError>;
}

/// Counters a reader watches. Text grows often and can be batched; status cannot wait.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Revisions {
    pub status: u64,
    pub text: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveSegment {
    pub message_id: Uuid,
    /// Changes when the text is replaced rather than extended.
    pub generation: u64,
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default)]
struct LiveChat {
    running: bool,
    compacting: bool,
    stopping: bool,
    activity: Option<Activity>,
    segment: Option<LiveSegment>,
    blocking: Option<Interaction>,
    deferred: Option<Interaction>,
    offers: Vec<Interaction>,
    /// The server-issued identity of each card. Provider request ids can recur.
    tokens: HashMap<String, u64>,
}

impl LiveChat {
    fn idle(&self) -> bool {
        !self.running
            && !self.compacting
            && self.segment.is_none()
            && self.blocking.is_none()
            && self.deferred.is_none()
            && self.offers.is_empty()
    }
}

/// Fed by every queue event from startup, so a reader that joins late misses nothing.
pub struct LiveMonitor {
    chats: Mutex<HashMap<Uuid, LiveChat>>,
    revisions: watch::Sender<Revisions>,
    generations: std::sync::atomic::AtomicU64,
    approvals: Option<Arc<AppApprovals>>,
}

impl LiveMonitor {
    pub fn new(approvals: Option<Arc<AppApprovals>>) -> Self {
        Self {
            chats: Default::default(),
            revisions: watch::Sender::new(Revisions::default()),
            generations: Default::default(),
            approvals,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Revisions> {
        self.revisions.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, LiveChat>> {
        self.chats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Pass events on unchanged, recording each first. Never waits on a reader.
    pub fn tap(
        self: Arc<Self>,
        mut input: mpsc::UnboundedReceiver<QueueEvent>,
    ) -> (
        mpsc::UnboundedReceiver<QueueEvent>,
        impl Future<Output = ()>,
    ) {
        let (output, events) = mpsc::unbounded_channel();
        let forward = async move {
            while let Some(event) = input.recv().await {
                self.apply(&event);
                if output.send(event).is_err() {
                    break;
                }
            }
        };
        (events, forward)
    }

    pub fn apply(&self, event: &QueueEvent) {
        match event {
            QueueEvent::Started(chat) => self.change(*chat, |live| {
                live.running = true;
                live.stopping = false;
                live.activity = Some(Activity::Starting);
                live.segment = None;
                live.blocking = None;
            }),
            // The queue names the active entry only until a stop is requested.
            QueueEvent::Snapshot(chat, queue) => self.change(*chat, |live| {
                live.stopping = live.running && queue.active_entry.is_none();
            }),
            QueueEvent::CompactionStarted(chat) => {
                self.change(*chat, |live| live.compacting = true)
            }
            QueueEvent::CompactionFinished(chat, _) => {
                self.change(*chat, |live| live.compacting = false)
            }
            QueueEvent::Answered(chat, id) => self.change(*chat, |live| {
                if live.blocking.as_ref().is_some_and(|card| card.id == *id) {
                    live.blocking = None;
                    live.activity = Some(Activity::Working);
                }
                if live.deferred.as_ref().is_some_and(|card| card.id == *id) {
                    live.deferred = None;
                }
            }),
            QueueEvent::Finished(chat, _) => self.change(*chat, |live| {
                live.running = false;
                live.stopping = false;
                live.activity = None;
                live.segment = None;
                live.blocking = None;
            }),
            QueueEvent::Error(chat, _) => self.change(*chat, |_| {}),
            QueueEvent::Conversation(event) => self.conversation(event),
        }
    }

    fn conversation(&self, event: &ConversationEvent) {
        match event {
            ConversationEvent::AssistantDelta {
                chat_id,
                message_id,
                delta,
            } => self.write(*chat_id, *message_id, delta, false),
            ConversationEvent::AssistantSnapshot {
                chat_id,
                message_id,
                text,
            } => self.write(*chat_id, *message_id, text, true),
            ConversationEvent::AssistantMessage(message) => self.change(message.chat_id, |live| {
                if live
                    .segment
                    .as_ref()
                    .is_some_and(|segment| segment.message_id == message.id)
                {
                    live.segment = None;
                }
            }),
            // The next message answers, or passes over, a question that did not wait.
            ConversationEvent::UserMessage(message) => {
                self.change(message.chat_id, |live| live.deferred = None)
            }
            ConversationEvent::UserAnswer(message) => self.change(message.chat_id, |_| {}),
            ConversationEvent::Activity { chat_id, activity } => {
                self.change(*chat_id, |live| live.activity = Some(*activity))
            }
            ConversationEvent::Interaction {
                chat_id,
                interaction,
            } => self.change(*chat_id, |live| {
                let token = self
                    .generations
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                live.tokens.insert(interaction.id.clone(), token);
                if !interaction.deferred {
                    live.blocking = Some(interaction.clone());
                } else if AppApprovals::owns(&interaction.id) {
                    if live.offers.len() == MAX_OFFERS {
                        live.offers.remove(0);
                    }
                    live.offers.push(interaction.clone());
                } else {
                    live.deferred = Some(interaction.clone());
                }
            }),
            ConversationEvent::InteractionResolved { chat_id, id } => {
                self.change(*chat_id, |live| {
                    if live.blocking.as_ref().is_some_and(|card| card.id == *id) {
                        live.blocking = None;
                        live.activity = Some(Activity::Working);
                    }
                    live.offers.retain(|card| card.id != *id);
                })
            }
            ConversationEvent::ReplyCompleted { chat_id, .. } => self.change(*chat_id, |_| {}),
            _ => {}
        }
    }

    /// The cards waiting in a chat, each with the identity a remote client answers by.
    pub fn cards(&self, chat: Uuid) -> Vec<(u64, Interaction)> {
        let live = self.capture(chat);
        live.blocking
            .iter()
            .chain(&live.deferred)
            .chain(&live.offers)
            .filter_map(|card| Some((*live.tokens.get(&card.id)?, card.clone())))
            .collect()
    }

    /// Claim a question that did not wait, so only one client answers it.
    pub fn take_deferred(&self, chat: Uuid, id: &str) -> Option<Interaction> {
        let mut taken = None;
        self.change(chat, |live| {
            if live.deferred.as_ref().is_some_and(|card| card.id == id) {
                taken = live.deferred.take();
            }
        });
        taken
    }

    /// Show the question again when its answer could not be queued.
    pub fn restore_deferred(&self, chat: Uuid, card: Interaction) {
        self.change(chat, |live| {
            live.deferred.get_or_insert(card);
        });
    }

    /// Close a question the user dismissed on the Mac.
    pub fn dismiss_deferred(&self, chat: Uuid) {
        self.change(chat, |live| live.deferred = None);
    }

    fn change(&self, chat: Uuid, apply: impl FnOnce(&mut LiveChat)) {
        {
            let mut chats = self.lock();
            let live = chats.entry(chat).or_default();
            apply(live);
            if live.idle() {
                chats.remove(&chat);
            }
        }
        self.revisions.send_modify(|r| r.status += 1);
    }

    fn write(&self, chat: Uuid, message_id: Uuid, text: &str, replace: bool) {
        let started = {
            let mut chats = self.lock();
            let live = chats.entry(chat).or_default();
            let started = live
                .segment
                .as_ref()
                .is_none_or(|segment| segment.message_id != message_id);
            if started || replace {
                let generation = self
                    .generations
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                live.segment = Some(LiveSegment {
                    message_id,
                    generation,
                    text: String::new(),
                    truncated: false,
                });
            }
            if let Some(segment) = &mut live.segment
                && !segment.truncated
            {
                let mut end = text.len().min(MAX_LIVE_TEXT - segment.text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                segment.text.push_str(&text[..end]);
                segment.truncated = end < text.len();
            }
            started
        };
        self.revisions.send_modify(|r| {
            r.text += 1;
            r.status += u64::from(started);
        });
    }

    pub fn segment(&self, chat: Uuid) -> Option<LiveSegment> {
        self.lock().get(&chat)?.segment.clone()
    }

    fn capture(&self, chat: Uuid) -> LiveChat {
        let mut live = self.lock().get(&chat).cloned().unwrap_or_default();
        live.offers.retain(|card| self.offer_open(card));
        live
    }

    /// Cards answered after their turn ended report nothing, so ask their owner.
    fn offer_open(&self, card: &Interaction) -> bool {
        self.approvals
            .as_ref()
            .is_none_or(|approvals| approvals.is_offer_open(&card.id))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatStatus {
    Idle,
    Starting,
    Connecting,
    Working,
    Thinking,
    Responding,
    Compacting,
    Waiting,
    Stopping,
    Paused,
    Failed,
    Stopped,
}

fn live_status(live: &LiveChat) -> Option<ChatStatus> {
    if live.blocking.is_some() {
        return Some(ChatStatus::Waiting);
    }
    if live.stopping {
        return Some(ChatStatus::Stopping);
    }
    if live.compacting {
        return Some(ChatStatus::Compacting);
    }
    live.running
        .then(|| match live.activity.unwrap_or(Activity::Starting) {
            Activity::Compacting => ChatStatus::Compacting,
            Activity::Starting => ChatStatus::Starting,
            Activity::Connecting => ChatStatus::Connecting,
            Activity::Working => ChatStatus::Working,
            Activity::Thinking => ChatStatus::Thinking,
            Activity::Responding => ChatStatus::Responding,
            Activity::Waiting => ChatStatus::Waiting,
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    Approval,
    Questions,
    Plan,
    Link,
    Form,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PendingQuestion {
    pub prompt: String,
    pub options: Vec<String>,
}

/// What a reader may see of a card. Arguments, links and form fields stay on the Mac.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PendingSummary {
    pub kind: PendingKind,
    pub title: String,
    pub questions: Vec<PendingQuestion>,
}

fn summary(card: &Interaction) -> PendingSummary {
    let mut questions = Vec::new();
    let kind = match &card.kind {
        InteractionKind::Approval(_) => PendingKind::Approval,
        InteractionKind::Questions(all) => {
            questions = all
                .iter()
                .map(|q| {
                    if q.secret {
                        PendingQuestion {
                            prompt: "Private question".into(),
                            options: Vec::new(),
                        }
                    } else {
                        PendingQuestion {
                            prompt: q.prompt.clone(),
                            options: q.options.clone(),
                        }
                    }
                })
                .collect();
            PendingKind::Questions
        }
        InteractionKind::LeavePlan { .. } => PendingKind::Plan,
        InteractionKind::OpenLink(_) => PendingKind::Link,
        InteractionKind::Form(_) => PendingKind::Form,
    };
    PendingSummary {
        kind,
        title: card.title.clone(),
        questions,
    }
}

/// Queue pause reasons can carry raw provider errors; only the app's own text is passed on.
fn pause_reason(reason: &str) -> String {
    const OWN: [&str; 3] = [
        "Response stopped. Resume to send queued messages.",
        "A steered message has uncertain delivery.",
        "The previous response failed. Review the conversation before resuming.",
    ];
    if OWN.contains(&reason) {
        reason.into()
    } else {
        "The queue is paused. Review it on your Mac.".into()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectName {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatSummary {
    pub id: Uuid,
    pub title: String,
    pub project: Option<Uuid>,
    pub parent: Option<Uuid>,
    pub updated_at_ms: i64,
    pub status: ChatStatus,
    pub queued: u64,
    pub attention: bool,
    pub last_reply: Option<Uuid>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Overview {
    pub projects: Vec<ProjectName>,
    pub chats: Vec<ChatSummary>,
}

/// Newest last. `older` is where the next, older page starts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryPage {
    pub messages: Vec<MessagePreview>,
    pub older: Option<HistoryCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatDetail {
    pub id: Uuid,
    pub title: String,
    pub updated_at_ms: i64,
    pub status: ChatStatus,
    pub queued: u64,
    pub paused: Option<String>,
    pub pending: Vec<PendingSummary>,
    pub history: HistoryPage,
    pub live: Option<LiveSegment>,
    pub last_reply: Option<Uuid>,
    pub project: Option<Uuid>,
}

#[derive(Debug, thiserror::Error)]
pub enum MonitorError {
    #[error("This chat is not available.")]
    NotFound,
    #[error("Chat storage failed: {0}")]
    Storage(#[from] PersistenceError),
    #[error("Queue storage failed: {0}")]
    Queue(#[source] PersistenceError),
}

/// Reads only: nothing here resumes, answers, stops or saves.
pub struct MonitorService {
    queries: Arc<dyn MonitorQueries>,
    queue: Arc<dyn QueueQueries>,
    workspace: Arc<dyn WorkspaceQueries>,
    changes: Arc<dyn ChangeFeed>,
    live: Arc<LiveMonitor>,
}

fn title(title: &str) -> String {
    let title: String = title.chars().take(200).collect();
    if title.trim().is_empty() {
        "Untitled".into()
    } else {
        title
    }
}

impl MonitorService {
    pub fn new(
        queries: Arc<dyn MonitorQueries>,
        queue: Arc<dyn QueueQueries>,
        workspace: Arc<dyn WorkspaceQueries>,
        changes: Arc<dyn ChangeFeed>,
        live: Arc<LiveMonitor>,
    ) -> Self {
        Self {
            queries,
            queue,
            workspace,
            changes,
            live,
        }
    }

    pub fn live(&self) -> &LiveMonitor {
        &self.live
    }

    pub async fn version(&self) -> Result<i64, MonitorError> {
        Ok(self.changes.version().await?)
    }

    pub async fn overview(&self) -> Result<Overview, MonitorError> {
        let rows = self.queries.listed_chats(MAX_LISTED_CHATS).await?;
        let projects = self.workspace.list_projects().await?;
        let mut used = HashSet::new();
        // Copies no live text; nothing awaits while this is held.
        let live = self.live.lock();
        let none = LiveChat::default();
        let chats = rows
            .into_iter()
            .map(|row| {
                let live = live.get(&row.id).unwrap_or(&none);
                used.extend(row.project);
                let status = live_status(live).unwrap_or(if row.paused {
                    ChatStatus::Paused
                } else {
                    ChatStatus::Idle
                });
                ChatSummary {
                    id: row.id,
                    title: title(&row.title),
                    project: row.project,
                    parent: row.parent,
                    updated_at_ms: row.updated_at_ms,
                    queued: row.queued,
                    attention: row.paused
                        || live.blocking.is_some()
                        || live.deferred.is_some()
                        || live.offers.iter().any(|card| self.live.offer_open(card)),
                    status,
                    last_reply: row.last_reply,
                }
            })
            .collect();
        Ok(Overview {
            projects: projects
                .into_iter()
                .filter(|p| used.contains(&p.id))
                .map(|p| ProjectName {
                    id: p.id,
                    name: title(&p.name),
                })
                .collect(),
            chats,
        })
    }

    pub async fn detail(&self, chat: Uuid) -> Result<ChatDetail, MonitorError> {
        // Live state first: anything it has retired since is already committed for the reads.
        let mut live = self.live.capture(chat);
        let row = self
            .queries
            .listed_chat(chat)
            .await?
            .ok_or(MonitorError::NotFound)?;
        let history = self.history(chat, None).await?;
        let queue = self.queue.queue(chat).await.map_err(MonitorError::Queue)?;
        let status = match live_status(&live) {
            Some(status) => status,
            None if queue.paused.is_some() => ChatStatus::Paused,
            None => match self.workspace.last_turn(chat).await? {
                Some(turn) if turn.status == "failed" => ChatStatus::Failed,
                Some(turn) if turn.status == "interrupted" => ChatStatus::Stopped,
                _ => ChatStatus::Idle,
            },
        };
        // A saved message wins over its live copy.
        if let Some(segment) = &live.segment
            && history.messages.iter().any(|m| m.id == segment.message_id)
        {
            live.segment = None;
        }
        Ok(ChatDetail {
            id: chat,
            title: title(&row.title),
            updated_at_ms: row.updated_at_ms,
            status,
            queued: row.queued,
            paused: queue.paused.as_deref().map(pause_reason),
            pending: live
                .blocking
                .iter()
                .chain(&live.deferred)
                .chain(&live.offers)
                .map(summary)
                .collect(),
            history,
            live: live.segment,
            last_reply: row.last_reply,
            project: row.project,
        })
    }

    /// One page of saved messages, limited by rows and by bytes. Always makes progress.
    pub async fn history(
        &self,
        chat: Uuid,
        before: Option<HistoryCursor>,
    ) -> Result<HistoryPage, MonitorError> {
        if self.queries.listed_chat(chat).await?.is_none() {
            return Err(MonitorError::NotFound);
        }
        let rows = self
            .queries
            .message_previews(chat, before, PAGE_ROWS + 1, PREVIEW_CHARS)
            .await?;
        let total = rows.len();
        let mut bytes = 0;
        let mut messages = Vec::new();
        for row in rows.into_iter().take(PAGE_ROWS) {
            bytes += row.text.len();
            if bytes > PAGE_BYTES && !messages.is_empty() {
                break;
            }
            messages.push(row);
        }
        let older = messages
            .last()
            .filter(|_| messages.len() < total)
            .map(|m| HistoryCursor {
                created_at_ms: m.created_at_ms,
                id: m.id,
            });
        messages.reverse();
        Ok(HistoryPage { messages, older })
    }

    pub async fn message(
        &self,
        chat: Uuid,
        message: Uuid,
        offset: usize,
    ) -> Result<(String, bool), MonitorError> {
        if self.queries.listed_chat(chat).await?.is_none() {
            return Err(MonitorError::NotFound);
        }
        self.queries
            .message_chunk(chat, message, offset, PREVIEW_CHARS)
            .await?
            .ok_or(MonitorError::NotFound)
    }
}
