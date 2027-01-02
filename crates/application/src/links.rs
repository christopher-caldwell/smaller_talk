//! Linked chats: the tools an agent uses to start and message other chats, and the watcher
//! that wakes a parent when a child it drove finishes a turn.
//!
//! Every rule is enforced here, in the tool handlers. A provider may skip its approval prompt
//! (Auto and Full access), so unlinked access requires the app’s own approval.
mod ask;
mod history;
mod watch;

pub use history::{HistoryEntry, LinkedChatHistory};

use crate::*;
use async_trait::async_trait;
use chrono::{DateTime, SubsecRound, Utc};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use thiserror::Error;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Where a provider reaches the app's linked-chat tools. The token is the calling chat's
/// identity for this launch; it is never shared between chats.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedChatsEndpoint {
    pub url: String,
    pub token: String,
}

#[async_trait]
pub trait LinkedChatEndpoints: Send + Sync {
    async fn endpoint(&self, chat: Uuid) -> Result<LinkedChatsEndpoint, ExecutionError>;
}

#[async_trait]
pub trait LinkStore: Send + Sync {
    /// Original answer text, falling back to the reply body when no final answer was saved.
    async fn latest_answer(&self, chat: Uuid) -> Result<Option<String>, PersistenceError>;
    /// Up to `limit` messages of the chat in `(created_at, id)` order, starting with the one at
    /// `from`, or with the first message.
    async fn history_from(
        &self,
        chat: Uuid,
        from: Option<(DateTime<Utc>, Uuid)>,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, PersistenceError>;
    /// Last reply in this turn, excluding any later turns already saved.
    async fn turn_answer(
        &self,
        chat: Uuid,
        inputs: &[Uuid],
    ) -> Result<Option<String>, PersistenceError>;
    /// Persist the child chat, its settings, its brief, the link and the brief's origin at once.
    async fn start_linked_chat(
        &self,
        chat: NewChat,
        preferences: ChatPreferences,
        brief: QueuedMessage,
        parent: Uuid,
    ) -> Result<(), PersistenceError>;
    async fn link_of_child(&self, child: Uuid) -> Result<Option<ChatLink>, PersistenceError>;
    async fn links_of_parent(&self, parent: Uuid) -> Result<Vec<ChatLink>, PersistenceError>;
    /// Count one automatic wake-up unless the link is at `cap`; the new count, or `None`.
    async fn count_wakeup(&self, child: Uuid, cap: u32) -> Result<Option<u32>, PersistenceError>;
    /// Give back a wake-up counted for a message or note that was then not delivered.
    async fn return_wakeup(&self, child: Uuid) -> Result<(), PersistenceError>;
    async fn reset_wakeups(&self, parent: Uuid) -> Result<(), PersistenceError>;
    async fn record_origin(&self, origin: &MessageOrigin) -> Result<(), PersistenceError>;
    async fn forget_origin(&self, message: Uuid) -> Result<(), PersistenceError>;
    async fn origin(&self, message: Uuid) -> Result<Option<MessageOrigin>, PersistenceError>;
    async fn all_links(&self) -> Result<Vec<ChatLink>, PersistenceError>;
    async fn origins_in_chat(&self, chat: Uuid) -> Result<Vec<MessageOrigin>, PersistenceError>;
    /// Whether a schedule started the chat. One firing is one provider process, so a
    /// scheduled run cannot start chats.
    async fn is_scheduled_run(&self, chat: Uuid) -> Result<bool, PersistenceError>;
}

#[derive(Debug, Error)]
pub enum LinkedChatError {
    /// A rule refused the call. The text is written for the calling agent.
    #[error("{0}")]
    Refused(String),
    #[error("Linked chat storage failed: {0}")]
    Storage(#[from] PersistenceError),
}

fn refused(text: impl Into<String>) -> LinkedChatError {
    LinkedChatError::Refused(text.into())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartLinkedChatInput {
    pub brief: String,
    pub title: String,
    pub provider: Option<Provider>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartedLinkedChat {
    pub chat: Chat,
    pub preferences: ChatPreferences,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkRelation {
    Parent,
    Child,
}

impl LinkRelation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Parent => "parent",
            Self::Child => "child",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedChatSummary {
    pub id: Uuid,
    pub title: String,
    pub relation: LinkRelation,
    pub state: LinkedChatState,
    pub provider: Provider,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedChatAnswer {
    pub id: Uuid,
    pub title: String,
    pub state: LinkedChatState,
    /// The original final answer (never a shortened one), or the last reply when there is none.
    pub text: Option<String>,
    pub truncated: bool,
}

/// What the desktop must learn about, since these chats were not created by its own actions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinkedChatEvent {
    Started {
        chat: Chat,
        preferences: ChatPreferences,
        parent: Uuid,
    },
}

/// The wording of one request to read a chat that is not linked to the caller.
struct Share {
    title: &'static str,
    source_label: &'static str,
    explanation: &'static str,
    declined: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LiveStatus {
    Running,
    Waiting,
    Finished(TurnOutcome),
}

#[derive(Default)]
struct Live {
    status: HashMap<Uuid, LiveStatus>,
    /// User-role messages delivered in each chat's running turn.
    inputs: HashMap<Uuid, Vec<Uuid>>,
    /// Children that messaged their parent in the running turn.
    messaged_parent: HashSet<Uuid>,
    /// Each parent's queued note, which later notes join while it waits.
    pending_note: HashMap<Uuid, Uuid>,
}

pub struct LinkedChatPorts {
    pub chats: Arc<dyn ChatQueries>,
    pub workspace: Arc<dyn WorkspaceQueries>,
    pub settings: Arc<dyn SettingsQueries>,
    pub queue_queries: Arc<dyn QueueQueries>,
    pub store: Arc<dyn LinkStore>,
    pub conversation: Arc<ConversationService>,
    pub queue: QueueCoordinator,
    pub approvals: Arc<AppApprovals>,
}

pub struct LinkedChatService {
    ports: LinkedChatPorts,
    events: mpsc::UnboundedSender<LinkedChatEvent>,
    live: std::sync::Mutex<Live>,
    /// Starts are checked against the child limits one at a time.
    starting: tokio::sync::Mutex<()>,
    /// Where an answer that could not be delivered is reported.
    pub(crate) queue_events: std::sync::OnceLock<mpsc::WeakUnboundedSender<QueueEvent>>,
}

impl LinkedChatService {
    pub fn new(ports: LinkedChatPorts, events: mpsc::UnboundedSender<LinkedChatEvent>) -> Self {
        Self {
            ports,
            events,
            live: Default::default(),
            starting: Default::default(),
            queue_events: Default::default(),
        }
    }

    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn require_enabled(&self) -> Result<AppSettings, LinkedChatError> {
        let settings = self.ports.settings.app_settings().await?;
        if !settings.linked_chats_enabled {
            return Err(refused("Linked chats are turned off in Settings."));
        }
        Ok(settings)
    }

    /// Whether the linked-chat tools are offered: the setting is on.
    pub async fn offered(&self) -> Result<bool, LinkedChatError> {
        Ok(self
            .ports
            .settings
            .app_settings()
            .await?
            .linked_chats_enabled)
    }

    /// Whether a schedule started the chat, which therefore cannot ask other chats.
    pub async fn is_scheduled_run(&self, chat: Uuid) -> Result<bool, LinkedChatError> {
        Ok(self.ports.store.is_scheduled_run(chat).await?)
    }

    /// Whether the caller was started by another chat, and so may not start chats itself.
    pub async fn is_child(&self, caller: Uuid) -> Result<bool, LinkedChatError> {
        Ok(self.ports.store.link_of_child(caller).await?.is_some())
    }

    /// Whether the caller may not start chats: it is a linked chat or a scheduled run.
    pub async fn starts_no_chats(&self, caller: Uuid) -> Result<bool, LinkedChatError> {
        Ok(self.is_child(caller).await? || self.ports.store.is_scheduled_run(caller).await?)
    }

    async fn relation(
        &self,
        caller: Uuid,
        target: Uuid,
    ) -> Result<Option<LinkRelation>, LinkedChatError> {
        if self
            .ports
            .store
            .link_of_child(caller)
            .await?
            .is_some_and(|link| link.parent == target)
        {
            return Ok(Some(LinkRelation::Parent));
        }
        if self
            .ports
            .store
            .link_of_child(target)
            .await?
            .is_some_and(|link| link.parent == caller)
        {
            return Ok(Some(LinkRelation::Child));
        }
        Ok(None)
    }

    /// Resolve once, before checking the link or requesting approval. Never list candidates.
    async fn target_id(&self, caller: Uuid, target: &str) -> Result<Uuid, LinkedChatError> {
        let target = target.trim();
        if target.is_empty() {
            return Err(refused("A chat UUID or exact title is required."));
        }
        let id = if let Ok(id) = Uuid::parse_str(target) {
            id
        } else {
            let wanted = target.to_lowercase();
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
                    "No single chat has that title. Ask the user for a UUID or unique exact title. Do not guess.",
                ));
            };
            found.id
        };
        if id == caller {
            return Err(refused("That is this chat. Name a different chat."));
        }
        Ok(id)
    }

    async fn active_target(&self, id: Uuid) -> Result<Chat, LinkedChatError> {
        self.ports
            .chats
            .find_chat(id)
            .await?
            .filter(|chat| chat.archived_at.is_none())
            .ok_or_else(|| refused("That chat was archived or deleted."))
    }

    pub async fn start_chat(
        &self,
        caller: Uuid,
        input: StartLinkedChatInput,
    ) -> Result<StartedLinkedChat, LinkedChatError> {
        let settings = self.require_enabled().await?;
        let parent = self
            .ports
            .chats
            .find_chat(caller)
            .await?
            .ok_or_else(|| refused("This chat no longer exists."))?;
        if parent.archived_at.is_some() {
            return Err(refused("This chat is archived."));
        }
        if self.is_child(caller).await? {
            return Err(refused(
                "A linked chat cannot start chats of its own. Ask the chat that started this one, with send_message.",
            ));
        }
        if self.ports.store.is_scheduled_run(caller).await? {
            return Err(refused(
                "A chat started by a schedule cannot start other chats. Do the work in this chat.",
            ));
        }
        let parent_preferences = self.ports.workspace.preferences(caller).await?;
        if parent_preferences.execution.plan_mode {
            return Err(refused(
                "Starting a chat is not allowed in Plan mode. Include it in your plan instead; the user decides when to leave Plan mode.",
            ));
        }
        let brief = input.brief.trim();
        if brief.is_empty() {
            return Err(refused(
                "Write a brief. It is the new chat's first message, and its agent cannot see this conversation.",
            ));
        }
        let title: String = input
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(80)
            .collect();
        if title.is_empty() {
            return Err(refused("Give the new chat a short title."));
        }
        let execution = self
            .child_settings(&parent_preferences.execution, &input, &settings)
            .await?;
        let _one_at_a_time = self.starting.lock().await;
        let mut active = 0;
        let mut unarchived = 0;
        for link in self.ports.store.links_of_parent(caller).await? {
            let Some(child) = self.ports.chats.find_chat(link.child).await? else {
                continue;
            };
            if child.archived_at.is_some() {
                continue;
            }
            unarchived += 1;
            let running = matches!(
                self.live().status.get(&child.id),
                Some(LiveStatus::Running | LiveStatus::Waiting)
            );
            if running
                || !self
                    .ports
                    .queue_queries
                    .queue(child.id)
                    .await?
                    .entries
                    .is_empty()
            {
                active += 1;
            }
        }
        if active >= MAX_ACTIVE_CHILDREN {
            return Err(refused(format!(
                "This chat already has {MAX_ACTIVE_CHILDREN} linked chats running or with queued messages. End your turn; you will be woken when one finishes."
            )));
        }
        if unarchived >= MAX_UNARCHIVED_CHILDREN {
            return Err(refused(format!(
                "This chat already has {MAX_UNARCHIVED_CHILDREN} linked chats that are not archived. Ask the user to archive some."
            )));
        }
        let preferences = ChatPreferences {
            project_id: parent_preferences.project_id.clone(),
            execution,
            binding_workspace: None,
            new_session: false,
        };
        let id = Uuid::new_v4();
        let created_at = Utc::now().trunc_subsecs(3);
        self.ports
            .store
            .start_linked_chat(
                NewChat {
                    id,
                    title: title.clone(),
                    created_at,
                    binding: None,
                },
                preferences.clone(),
                QueuedMessage {
                    id: Uuid::new_v4(),
                    chat_id: id,
                    draft: Draft {
                        text: brief.to_owned(),
                        ..Default::default()
                    },
                    state: "pending".into(),
                    error: None,
                },
                caller,
            )
            .await?;
        let chat = Chat {
            id,
            title,
            created_at,
            binding: None,
            archived_at: None,
        };
        DiagnosticEvent::new("linked_chats", "chat_started")
            .chat(caller)
            .fact("child", id.to_string())
            .fact("provider", preferences.execution.provider.label())
            .record();
        let _ = self.events.send(LinkedChatEvent::Started {
            chat: chat.clone(),
            preferences: preferences.clone(),
            parent: caller,
        });
        // As for a chat the user starts: deliver the first message now.
        self.ports.queue.resume(id);
        Ok(StartedLinkedChat { chat, preferences })
    }

    /// The parent's settings, with the call's choices, never above the parent's permissions.
    /// Fill in the provider and model a `start_chat` approval would give the new chat, so the
    /// card shows what the user is agreeing to. Left blank if they cannot be worked out; the
    /// tool itself reports the reason once it runs.
    pub async fn describe_start_chat(&self, caller: Uuid, preview: &mut LinkedChatPreview) {
        let resolved = async {
            let settings = self.ports.settings.app_settings().await.ok()?;
            let parent = self.ports.workspace.preferences(caller).await.ok()?;
            let provider = match preview.requested_provider.as_deref() {
                None => None,
                Some(key) => Some(Provider::from_key(key)?),
            };
            let input = StartLinkedChatInput {
                brief: preview.brief.clone(),
                title: preview.title.clone(),
                provider,
                model: preview.requested_model.clone(),
                effort: preview.requested_effort.clone(),
            };
            let execution = self
                .child_settings(&parent.execution, &input, &settings)
                .await
                .ok()?;
            let model = match &execution.model {
                Some(id) => Some(
                    self.ports
                        .conversation
                        .capabilities(execution.provider)
                        .await
                        .ok()
                        .and_then(|caps| caps.models.into_iter().find(|m| m.id == *id))
                        .map_or_else(|| id.clone(), |m| m.label),
                ),
                None => None,
            };
            Some((execution.provider.label().to_owned(), model))
        };
        if let Ok(Some((provider, model))) =
            tokio::time::timeout(std::time::Duration::from_secs(3), resolved).await
        {
            preview.provider_label = Some(provider);
            preview.model_label = model;
        }
    }

    async fn child_settings(
        &self,
        parent: &ExecutionSettings,
        input: &StartLinkedChatInput,
        settings: &AppSettings,
    ) -> Result<ExecutionSettings, LinkedChatError> {
        derived_settings(&self.ports.conversation, parent, input, settings)
            .await
            .map_err(refused)
    }

    pub async fn send_message(
        &self,
        caller: Uuid,
        target: &str,
        message: &str,
    ) -> Result<(), LinkedChatError> {
        self.require_enabled().await?;
        let message = message.trim();
        if message.is_empty() {
            return Err(refused("The message is empty."));
        }
        let target = self.target_id(caller, target).await?;
        let relation = self.relation(caller, target).await?.ok_or_else(|| {
            refused("That chat is not linked. Use ask_chat with its UUID or exact title to request approval.")
        })?;
        self.active_target(target).await?;
        let sender = self
            .ports
            .chats
            .find_chat(caller)
            .await?
            .map_or_else(|| "Untitled".to_owned(), |chat| chat.title);
        // Counted before delivery so two messages cannot both pass the cap; given back below
        // if delivery is refused.
        if relation == LinkRelation::Parent
            && self
                .ports
                .store
                .count_wakeup(caller, MAX_AUTOMATIC_WAKEUPS)
                .await?
                .is_none()
        {
            return Err(refused(format!(
                "This chat has woken the chat that started it {MAX_AUTOMATIC_WAKEUPS} times since the user last wrote there. Wait for the user."
            )));
        }
        let text = linked_chat_message(&sender, caller, message);
        let delivered = self
            .deliver(target, caller, OriginKind::Message, text)
            .await;
        if relation == LinkRelation::Parent {
            if delivered.is_ok() {
                // Its own message says enough; the end of this turn does not send a note too.
                self.live().messaged_parent.insert(caller);
            } else {
                self.ports.store.return_wakeup(caller).await?;
            }
        }
        delivered.map(|_| ())
    }

    /// Queue an agent's message for a chat, with its origin saved before it can be sent.
    async fn deliver(
        &self,
        chat: Uuid,
        origin: Uuid,
        kind: OriginKind,
        text: String,
    ) -> Result<LinkedEnqueueOutcome, LinkedChatError> {
        let id = Uuid::new_v4();
        let merge_into = match kind {
            OriginKind::Note => self.live().pending_note.get(&chat).copied(),
            _ => None,
        };
        self.ports
            .store
            .record_origin(&MessageOrigin {
                message_id: id,
                chat_id: chat,
                origin_chat_id: origin,
                kind,
            })
            .await?;
        let result = self
            .ports
            .queue
            .enqueue_linked(LinkedEnqueueInput {
                chat_id: chat,
                id,
                draft: Draft {
                    text,
                    ..Default::default()
                },
                merge_into,
                clear_draft: true,
            })
            .await;
        match result {
            Ok(LinkedEnqueueOutcome::Queued(entry)) => {
                if kind == OriginKind::Note {
                    self.live().pending_note.insert(chat, entry);
                }
                Ok(LinkedEnqueueOutcome::Queued(entry))
            }
            Ok(outcome) => {
                self.ports.store.forget_origin(id).await?;
                Ok(outcome)
            }
            Err(error) => {
                self.ports.store.forget_origin(id).await?;
                Err(refused(error.to_string()))
            }
        }
    }

    pub async fn list(&self, caller: Uuid) -> Result<Vec<LinkedChatSummary>, LinkedChatError> {
        self.require_enabled().await?;
        let mut linked = Vec::new();
        if let Some(link) = self.ports.store.link_of_child(caller).await? {
            linked.push((LinkRelation::Parent, link.parent));
        }
        for link in self.ports.store.links_of_parent(caller).await? {
            linked.push((LinkRelation::Child, link.child));
        }
        let mut summaries = Vec::new();
        for (relation, id) in linked {
            let Some(chat) = self.ports.chats.find_chat(id).await? else {
                continue;
            };
            let provider = self
                .ports
                .workspace
                .preferences(id)
                .await?
                .execution
                .provider;
            summaries.push(LinkedChatSummary {
                id,
                state: self.state(&chat).await?,
                title: chat.title,
                relation,
                provider,
            });
        }
        Ok(summaries)
    }

    async fn state(&self, chat: &Chat) -> Result<LinkedChatState, LinkedChatError> {
        if chat.archived_at.is_some() {
            return Ok(LinkedChatState::Archived);
        }
        let live = self.live().status.get(&chat.id).copied();
        match live {
            Some(LiveStatus::Running) => return Ok(LinkedChatState::Running),
            Some(LiveStatus::Waiting) => return Ok(LinkedChatState::WaitingForUser),
            _ => {}
        }
        let queue = self.ports.queue_queries.queue(chat.id).await?;
        if queue.paused.is_some() {
            return Ok(LinkedChatState::Paused);
        }
        if !queue.entries.is_empty() {
            return Ok(LinkedChatState::Running);
        }
        Ok(match live {
            Some(LiveStatus::Finished(TurnOutcome::Failed)) => LinkedChatState::Failed,
            Some(LiveStatus::Finished(TurnOutcome::Stopped)) => LinkedChatState::Stopped,
            Some(_) => LinkedChatState::Idle,
            None => match self.ports.workspace.last_turn(chat.id).await? {
                Some(turn) if turn.status == "failed" => LinkedChatState::Failed,
                Some(turn) if turn.status == "interrupted" => LinkedChatState::Stopped,
                _ => LinkedChatState::Idle,
            },
        })
    }

    /// The chat `caller` may now read once: a linked one, or one the user approves sharing.
    async fn readable_chat(
        &self,
        caller: Uuid,
        target: Uuid,
        share: Share,
    ) -> Result<Chat, LinkedChatError> {
        if self.relation(caller, target).await?.is_some() {
            return self
                .ports
                .chats
                .find_chat(target)
                .await?
                .ok_or_else(|| refused("That chat no longer exists."));
        }
        let reader = self.active_target(caller).await?;
        let source = self.active_target(target).await?;
        let card = ApprovalPresentation {
            action: ApprovalAction::Tool,
            fields: [(share.source_label, source), ("With", reader)]
                .into_iter()
                .map(|(label, chat)| ApprovalField {
                    label: label.into(),
                    value: format!("{} ({})", chat.title, chat.id),
                    monospace: false,
                })
                .collect(),
            explanation: Some(share.explanation.into()),
            raw_arguments: serde_json::json!({"from": target, "to": caller}).to_string(),
            allow_label: "Share once".into(),
            linked_chat: None,
        };
        if !self
            .ports
            .approvals
            .ask(caller, share.title, card)
            .await
            .map_err(|error| refused(error.to_string()))?
        {
            return Err(refused(share.declined));
        }
        self.require_enabled().await?;
        self.active_target(caller).await?;
        self.active_target(target).await
    }

    pub async fn read(
        &self,
        caller: Uuid,
        target: &str,
    ) -> Result<LinkedChatAnswer, LinkedChatError> {
        self.require_enabled().await?;
        let target = self.target_id(caller, target).await?;
        let share = Share {
            title: "Share another chat's latest answer?",
            source_label: "Share the latest answer from",
            explanation: "This allows one read and does not link the chats.",
            declined: "The user declined to share the answer.",
        };
        let chat = self.readable_chat(caller, target, share).await?;
        let text = self.ports.store.latest_answer(target).await?;
        let (text, truncated) = match &text {
            Some(text) => {
                let (kept, truncated) = truncate_bytes(text, READ_ANSWER_BYTES);
                (Some(kept.to_owned()), truncated)
            }
            None => (None, false),
        };
        Ok(LinkedChatAnswer {
            id: target,
            state: self.state(&chat).await?,
            title: chat.title,
            text,
            truncated,
        })
    }
}

/// The caller's settings with a tool call's choices of provider, model and effort, checked
/// against what the user can choose. The permission mode is always the caller's own, never the
/// user's default for new chats.
pub(crate) async fn derived_settings(
    conversation: &ConversationService,
    parent: &ExecutionSettings,
    input: &StartLinkedChatInput,
    settings: &AppSettings,
) -> Result<ExecutionSettings, String> {
    let provider = input.provider.unwrap_or(parent.provider);
    if !settings.provider(provider).enabled {
        return Err(format!(
            "{} is turned off in Settings. Choose another provider.",
            provider.label()
        ));
    }
    let same = provider == parent.provider;
    if !same
        && !provider
            .supported_permissions()
            .contains(&parent.permission_mode())
        && !provider
            .supported_permissions()
            .contains(&PermissionMode::Supervised)
    {
        return Err(format!(
            "{} cannot inherit the caller's permission mode. Start the chat with that provider's permissions explicitly.",
            provider.label()
        ));
    }
    let mut model = input
        .model
        .clone()
        .or_else(|| same.then(|| parent.model.clone()).flatten());
    let mut effort = input.effort.clone().or_else(|| {
        (same && input.model.is_none())
            .then(|| parent.effort.clone())
            .flatten()
    });
    if !same || input.model.is_some() || input.effort.is_some() {
        let caps = conversation
            .capabilities(provider)
            .await
            .map_err(|error| format!("Could not list {} models: {error}", provider.label()))?;
        let visible: Vec<_> = caps
            .models
            .iter()
            .filter(|m| settings.visible(provider, &m.id))
            .collect();
        let chosen = match &model {
            Some(id) => visible.iter().find(|m| m.id == *id).ok_or_else(|| {
                format!(
                    "Model {id:?} is not available for {}. Choose one of: {}.",
                    provider.label(),
                    visible
                        .iter()
                        .map(|m| m.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
            None => visible
                .iter()
                .find(|m| m.is_default)
                .or_else(|| visible.first())
                .ok_or_else(|| format!("{} has no available models.", provider.label()))?,
        };
        if let Some(level) = &effort
            && !chosen.efforts.contains(level)
        {
            return Err(format!(
                "Effort {level:?} is not available for {}. Choose one of: {}.",
                chosen.id,
                chosen.efforts.join(", ")
            ));
        }
        model = Some(chosen.id.clone());
        if effort.is_none() {
            effort = chosen.default_effort.clone();
        }
    }
    Ok(ExecutionSettings {
        provider,
        model,
        effort,
        plan_mode: false,
        // The parent's own mode, never the user's default for new chats.
        permissions: [(
            provider,
            provider.nearest_permission(parent.permission_mode()),
        )]
        .into(),
    })
}
