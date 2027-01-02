//! What a phone that the Mac owner gave chat control may do. Every change goes through the
//! services the desktop uses, checks exact identities at their owner and reports what the
//! desktop has to redraw. The Mac's settings bound which permission modes a phone can select.
use crate::*;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::PathBuf,
    sync::Arc,
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub const MAX_REMOTE_TEXT: usize = 64 * 1024;
pub const MAX_REMOTE_FILES: usize = 20;
const MAX_REMOTE_TITLE: usize = 200;
const MAX_REMOTE_PROJECT: usize = 100;
/// Approval context longer than this cannot be shown whole, so it is answered on the Mac.
const MAX_CARD_CHARS: usize = 16 * 1024;

/// Changes made from a phone, for the desktop window to apply.
#[derive(Clone, Debug)]
pub enum RemoteEvent {
    ChatCreated(Box<Chat>, Box<ChatPreferences>),
    ChatChanged(Box<Chat>),
    ChatDeleted(Uuid),
    ProjectsChanged(Vec<Project>),
    PreferencesChanged(Uuid, Box<ChatPreferences>),
    /// A card was answered; take it down if it is still showing.
    Resolved(Uuid, String),
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    #[error("{0}")]
    Invalid(String),
    #[error("This is no longer available. Refresh and try again.")]
    Missing,
    #[error("{0}")]
    Conflict(String),
    #[error("The Mac could not do that. Try again or check the Mac.")]
    Failed(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl RemoteError {
    fn failed(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Failed(Box::new(error))
    }
}

fn invalid(message: impl Into<String>) -> RemoteError {
    RemoteError::Invalid(message.into())
}

fn conflict(message: impl Into<String>) -> RemoteError {
    RemoteError::Conflict(message.into())
}

fn queue_error(error: RemoteQueueError) -> RemoteError {
    conflict(error.to_string())
}

/// Settings chosen on the phone. An omitted permission keeps the Mac's current choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice {
    pub provider: Provider,
    pub model: String,
    pub effort: Option<String>,
    pub plan: bool,
    pub permission: Option<PermissionMode>,
}

#[derive(Clone, Debug)]
pub struct RemoteModels {
    /// Enabled, signed-in providers with their visible models.
    pub providers: Vec<ProviderCapabilities>,
    pub default: Option<ModelChoice>,
    pub access_defaults: Vec<(Provider, PermissionMode)>,
}

pub fn phone_permission_allowed(configured: PermissionMode, requested: PermissionMode) -> bool {
    match requested {
        PermissionMode::ProviderDefault => false,
        PermissionMode::Supervised => true,
        _ => configured == requested || configured == PermissionMode::FullAccess,
    }
}

#[derive(Clone, Debug)]
pub struct StartRemoteChat {
    pub chat_id: Uuid,
    /// Names this send, so a repeat is recognized.
    pub operation: Uuid,
    pub project: Option<Uuid>,
    pub choice: Option<ModelChoice>,
    pub usage_provider: Option<Provider>,
    pub text: String,
    pub attachments: Vec<Attachment>,
}

pub enum RemoteSubmission {
    Submitted,
    Usage {
        provider: Provider,
        report: ProviderUsage,
    },
}

#[derive(Clone, Debug)]
pub struct QueuedSummary {
    pub id: Uuid,
    pub text: String,
    pub files: Vec<String>,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RemoteCard {
    pub token: u64,
    pub card: Interaction,
    /// Secret, form, link and oversized requests are answered on the Mac.
    pub mac_only: bool,
}

#[derive(Clone, Debug)]
pub struct RemoteChat {
    pub project: Option<Uuid>,
    pub choice: ModelChoice,
    pub permission: PermissionMode,
    pub run: RunState,
    pub queue: Vec<QueuedSummary>,
    pub paused: bool,
    pub cards: Vec<RemoteCard>,
}

#[derive(Clone, Debug)]
pub struct ArchivedChat {
    pub id: Uuid,
    pub title: String,
    pub project: Option<Uuid>,
}

#[derive(Clone, Debug, Default)]
pub struct CardAnswer {
    pub approved: bool,
    pub answers: BTreeMap<String, Vec<String>>,
}

pub struct RemotePorts {
    pub chats: Arc<ChatService>,
    pub workspace: Arc<WorkspaceService>,
    pub conversation: Arc<ConversationService>,
    pub queue: QueueCoordinator,
    pub queue_queries: Arc<dyn QueueQueries>,
    pub settings: Arc<SettingsService>,
    pub providers: Arc<dyn ProviderControl>,
    pub attachments: Arc<dyn AttachmentStorage>,
    pub approvals: Arc<AppApprovals>,
    pub live: Arc<LiveMonitor>,
}

pub struct RemoteControl {
    ports: RemotePorts,
    events: mpsc::UnboundedSender<RemoteEvent>,
    /// Serializes changes that read before they write.
    write: tokio::sync::Mutex<()>,
}

/// A card can be answered on a phone only when all of it can be shown there.
fn mac_only(card: &Interaction) -> bool {
    match &card.kind {
        InteractionKind::Approval(p) => {
            let size = p.raw_arguments.len()
                + p.explanation.as_ref().map_or(0, String::len)
                + p.fields.iter().map(|f| f.value.len()).sum::<usize>()
                + p.linked_chat.as_ref().map_or(0, |c| c.brief.len());
            size > MAX_CARD_CHARS
        }
        InteractionKind::Questions(all) => all.iter().any(|q| q.secret),
        InteractionKind::LeavePlan { detail } => detail.len() > MAX_CARD_CHARS * 4,
        InteractionKind::OpenLink(_) | InteractionKind::Form(_) => true,
    }
}

fn check_text(text: &str, attachments: &[Attachment]) -> Result<ComposerCommand, RemoteError> {
    if text.trim().is_empty() && attachments.is_empty() {
        return Err(invalid("Add a message or attachment first."));
    }
    if text.len() > MAX_REMOTE_TEXT {
        return Err(invalid("This message is too long to send from a phone."));
    }
    let images: u64 = attachments
        .iter()
        .filter(|a| a.is_image())
        .map(|a| a.byte_len)
        .sum();
    if attachments.len() > MAX_REMOTE_FILES || images > 80 * 1024 * 1024 {
        return Err(invalid(
            "Attach at most 20 files and 80 MiB of images per message.",
        ));
    }
    let command = composer_command(text);
    match command {
        ComposerCommand::Invalid(reason) => Err(invalid(reason)),
        ComposerCommand::Extension(_) => Err(invalid("Manage extensions on your Mac.")),
        ComposerCommand::Usage if !attachments.is_empty() => {
            Err(invalid("Use /usage alone, without attachments."))
        }
        ComposerCommand::Compact if !attachments.is_empty() => {
            Err(invalid("Use /compact alone, without attachments."))
        }
        _ => Ok(command),
    }
}

fn draft(text: String, attachments: Vec<Attachment>) -> Draft {
    Draft {
        selection_start: text.len(),
        selection_end: text.len(),
        text,
        attachments,
        ..Default::default()
    }
}

fn name(value: &str, limit: usize) -> Result<String, RemoteError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > limit || value.chars().any(char::is_control) {
        return Err(invalid(format!("Enter a name of 1 to {limit} characters.")));
    }
    Ok(value.to_owned())
}

fn choice(execution: &ExecutionSettings) -> ModelChoice {
    ModelChoice {
        provider: execution.provider,
        model: execution.model.clone().unwrap_or_default(),
        effort: execution.effort.clone(),
        plan: execution.plan_mode,
        permission: None,
    }
}

impl RemoteControl {
    pub fn new(ports: RemotePorts) -> (Arc<Self>, mpsc::UnboundedReceiver<RemoteEvent>) {
        let (events, receiver) = mpsc::unbounded_channel();
        let control = Arc::new(Self {
            ports,
            events,
            write: Default::default(),
        });
        (control, receiver)
    }

    fn notify(&self, event: RemoteEvent) {
        let _ = self.events.send(event);
    }

    async fn chat(&self, id: Uuid) -> Result<Chat, RemoteError> {
        self.ports
            .chats
            .find_chat(id)
            .await
            .map_err(RemoteError::failed)?
            .ok_or(RemoteError::Missing)
    }

    async fn open_chat(&self, id: Uuid) -> Result<Chat, RemoteError> {
        let chat = self.chat(id).await?;
        if chat.archived_at.is_some() {
            return Err(conflict("Restore this chat before changing it."));
        }
        Ok(chat)
    }

    async fn run_state(&self, chat: Uuid) -> Result<RunState, RemoteError> {
        self.ports.queue.run_state(chat).await.map_err(queue_error)
    }

    async fn idle(&self, chat: Uuid) -> Result<(), RemoteError> {
        if self.run_state(chat).await?.busy() {
            return Err(conflict("Wait for the response to finish first."));
        }
        Ok(())
    }

    async fn app_settings(&self) -> Result<AppSettings, RemoteError> {
        self.ports
            .settings
            .load()
            .await
            .map_err(RemoteError::failed)
    }

    async fn catalog(
        &self,
        settings: &AppSettings,
        provider: Provider,
    ) -> Option<ProviderCapabilities> {
        if !settings.provider(provider).enabled
            || self.ports.providers.readiness(provider).await != ProviderReadiness::Ready
        {
            return None;
        }
        let mut caps = self.ports.conversation.capabilities(provider).await.ok()?;
        caps.models.retain(|m| settings.visible(provider, &m.id));
        (!caps.models.is_empty()).then_some(caps)
    }

    async fn provider_usage(&self, provider: Provider) -> Result<RemoteSubmission, RemoteError> {
        if !self.app_settings().await?.provider(provider).enabled {
            return Err(invalid(format!(
                "Enable {} on your Mac first.",
                provider.label()
            )));
        }
        self.ports
            .conversation
            .provider_usage(provider)
            .await
            .map(|report| RemoteSubmission::Usage { provider, report })
            .map_err(|error| conflict(error.to_string()))
    }

    pub async fn models(&self) -> Result<RemoteModels, RemoteError> {
        let settings = self.app_settings().await?;
        let mut providers = Vec::new();
        for provider in PROVIDERS {
            providers.extend(self.catalog(&settings, provider).await);
        }
        let preferred = settings.default_execution.as_ref().filter(|d| {
            providers.iter().any(|p| {
                p.provider == d.provider
                    && d.model
                        .as_ref()
                        .is_none_or(|id| p.models.iter().any(|m| m.id == *id))
            })
        });
        let default = preferred
            .map(|d| d.provider)
            .and_then(|provider| providers.iter().find(|p| p.provider == provider))
            .or_else(|| providers.first())
            .and_then(|caps| {
                let wanted = preferred.and_then(|d| d.model.as_ref());
                let model = caps
                    .models
                    .iter()
                    .find(|m| wanted == Some(&m.id))
                    .or_else(|| caps.models.iter().find(|m| m.is_default))
                    .or_else(|| caps.models.first())?;
                Some(ModelChoice {
                    provider: caps.provider,
                    model: model.id.clone(),
                    effort: preferred
                        .and_then(|d| d.effort.clone())
                        .filter(|e| model.allows_effort(e))
                        .or_else(|| model.default_effort.clone()),
                    plan: caps.provider.supports_plan_mode()
                        && preferred.is_some_and(|d| d.plan_mode),
                    permission: None,
                })
            });
        let access_defaults = providers
            .iter()
            .map(|caps| {
                (
                    caps.provider,
                    settings.provider(caps.provider).default_permissions,
                )
            })
            .collect();
        Ok(RemoteModels {
            providers,
            default,
            access_defaults,
        })
    }

    /// Keep the current access unless the phone selects a mode allowed by the Mac.
    async fn execution(
        &self,
        choice: &ModelChoice,
        mut base: ExecutionSettings,
    ) -> Result<ExecutionSettings, RemoteError> {
        let settings = self.app_settings().await?;
        let caps = self
            .catalog(&settings, choice.provider)
            .await
            .ok_or_else(|| conflict("That provider is not available. Check it on your Mac."))?;
        let model = caps
            .models
            .iter()
            .find(|m| m.id == choice.model)
            .ok_or_else(|| conflict("That model is not available. Choose another."))?;
        if let Some(effort) = &choice.effort
            && !model.allows_effort(effort)
        {
            return Err(invalid("That effort is not available for this model."));
        }
        if choice.plan && !choice.provider.supports_plan_mode() {
            return Err(invalid(
                "Plan mode is unavailable with this provider. Switch to Chat.",
            ));
        }
        base.provider = choice.provider;
        base.model = Some(choice.model.clone());
        base.effort = choice
            .effort
            .clone()
            .or_else(|| model.default_effort.clone());
        base.plan_mode = choice.plan;
        if let Some(permission) = choice.permission {
            let configured = settings.provider(choice.provider).default_permissions;
            if !choice
                .provider
                .supported_permissions()
                .contains(&permission)
                || !phone_permission_allowed(configured, permission)
            {
                return Err(invalid("This access level must be set on the Mac."));
            }
            base.permissions.insert(choice.provider, permission);
        }
        Ok(base)
    }

    pub async fn projects(&self) -> Result<Vec<Project>, RemoteError> {
        self.ports
            .workspace
            .list_projects()
            .await
            .map_err(RemoteError::failed)
    }

    async fn project(&self, id: Uuid) -> Result<Project, RemoteError> {
        self.projects()
            .await?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or(RemoteError::Missing)
    }

    async fn projects_changed(&self) {
        if let Ok(projects) = self.projects().await {
            self.notify(RemoteEvent::ProjectsChanged(projects));
        }
    }

    /// A working folder can only be one a project on this Mac already uses, named by that
    /// project. A phone never sends a path.
    pub async fn create_project(
        &self,
        id: Uuid,
        title: &str,
        folder_from: Option<Uuid>,
    ) -> Result<(), RemoteError> {
        let title = name(title, MAX_REMOTE_PROJECT)?;
        let _write = self.write.lock().await;
        if self.projects().await?.iter().any(|p| p.id == id) {
            return Ok(());
        }
        let folder: Option<PathBuf> = match folder_from {
            Some(source) => Some(
                self.project(source)
                    .await?
                    .folder
                    .ok_or_else(|| conflict("That project has no working folder."))?,
            ),
            None => None,
        };
        self.ports
            .workspace
            .save_project(Project {
                id,
                name: title,
                folder,
            })
            .await
            .map_err(|e| conflict(e.to_string()))?;
        self.projects_changed().await;
        Ok(())
    }

    pub async fn rename_project(&self, id: Uuid, title: &str) -> Result<(), RemoteError> {
        let title = name(title, MAX_REMOTE_PROJECT)?;
        let _write = self.write.lock().await;
        let mut project = self.project(id).await?;
        project.name = title;
        self.ports
            .workspace
            .save_project(project)
            .await
            .map_err(|e| conflict(e.to_string()))?;
        self.projects_changed().await;
        Ok(())
    }

    /// Chats are kept and become unassigned.
    pub async fn remove_project(&self, id: Uuid) -> Result<(), RemoteError> {
        let _write = self.write.lock().await;
        self.ports
            .workspace
            .remove_project(id)
            .await
            .map_err(|_| RemoteError::Missing)?;
        self.projects_changed().await;
        Ok(())
    }

    pub async fn rename_chat(&self, id: Uuid, title: &str) -> Result<(), RemoteError> {
        let title = name(title, MAX_REMOTE_TITLE)?;
        self.open_chat(id).await?;
        let chat = self
            .ports
            .chats
            .rename_chat(id, title)
            .await
            .map_err(RemoteError::failed)?;
        self.notify(RemoteEvent::ChatChanged(Box::new(chat)));
        Ok(())
    }

    async fn preferences(&self, chat: Uuid) -> Result<ChatPreferences, RemoteError> {
        self.ports
            .workspace
            .preferences(chat)
            .await
            .map_err(RemoteError::failed)
    }

    async fn save_preferences(&self, chat: Uuid, next: ChatPreferences) -> Result<(), RemoteError> {
        self.ports
            .workspace
            .save_preferences(chat, next)
            .await
            .map_err(RemoteError::failed)?;
        let saved = self.preferences(chat).await?;
        self.notify(RemoteEvent::PreferencesChanged(chat, Box::new(saved)));
        Ok(())
    }

    pub async fn assign(&self, chat: Uuid, project: Option<Uuid>) -> Result<(), RemoteError> {
        let _write = self.write.lock().await;
        self.open_chat(chat).await?;
        self.idle(chat).await?;
        if let Some(project) = project {
            self.project(project).await?;
        }
        let mut preferences = self.preferences(chat).await?;
        preferences.project_id = project.map(|id| id.to_string());
        self.save_preferences(chat, preferences).await
    }

    /// Queued messages are sent with the settings in place when they leave.
    pub async fn set_model(&self, chat: Uuid, choice: &ModelChoice) -> Result<(), RemoteError> {
        let _write = self.write.lock().await;
        self.open_chat(chat).await?;
        self.idle(chat).await?;
        let mut preferences = self.preferences(chat).await?;
        preferences.execution = self.execution(choice, preferences.execution).await?;
        self.save_preferences(chat, preferences).await
    }

    pub async fn set_archived(&self, chat: Uuid, archived: bool) -> Result<(), RemoteError> {
        self.chat(chat).await?;
        let chat = self
            .ports
            .queue
            .set_archived(chat, archived)
            .await
            .map_err(|e| conflict(e.to_string()))?;
        self.notify(RemoteEvent::ChatChanged(Box::new(chat)));
        Ok(())
    }

    /// Ends a running response first, as deleting on the Mac does.
    pub async fn delete_chat(&self, chat: Uuid) -> Result<(), RemoteError> {
        self.chat(chat).await?;
        self.ports
            .queue
            .delete_chat(chat)
            .await
            .map_err(RemoteError::failed)?;
        self.notify(RemoteEvent::ChatDeleted(chat));
        Ok(())
    }

    /// Whether the message named `operation` is already queued or saved in this chat.
    pub async fn submitted(&self, chat: Uuid, operation: Uuid) -> Result<bool, RemoteError> {
        let queue = self
            .ports
            .queue_queries
            .queue(chat)
            .await
            .map_err(RemoteError::failed)?;
        if queue.entries.iter().any(|e| e.id == operation) {
            return Ok(true);
        }
        Ok(self
            .ports
            .conversation
            .list_messages(chat)
            .await
            .map_err(RemoteError::failed)?
            .iter()
            .any(|m| m.id == operation))
    }

    async fn enqueue(
        &self,
        chat: Uuid,
        id: Uuid,
        draft: Draft,
        question: Option<String>,
    ) -> Result<(), RemoteError> {
        self.ports
            .queue
            .enqueue_user(
                EnqueueInput {
                    chat_id: chat,
                    draft,
                },
                id,
                false,
                question,
            )
            .await
            .map_err(|error| match error {
                EnqueueError::Full { .. } | EnqueueError::EmptyMessage => {
                    conflict(error.to_string())
                }
                other => RemoteError::failed(other),
            })
    }

    /// Create a chat with its first message. Everything is checked before anything is saved,
    /// and a repeat of the same send changes nothing.
    pub async fn start(&self, input: StartRemoteChat) -> Result<RemoteSubmission, RemoteError> {
        match check_text(&input.text, &input.attachments)? {
            ComposerCommand::Usage => {
                let provider = match input
                    .usage_provider
                    .or(input.choice.as_ref().map(|choice| choice.provider))
                {
                    Some(provider) => provider,
                    None => {
                        let settings = self.app_settings().await?;
                        settings
                            .default_execution
                            .as_ref()
                            .map(|default| default.provider)
                            .filter(|&provider| settings.provider(provider).enabled)
                            .or_else(|| {
                                PROVIDERS
                                    .into_iter()
                                    .find(|&provider| settings.provider(provider).enabled)
                            })
                            .ok_or_else(|| invalid("Enable a provider on your Mac first."))?
                    }
                };
                return self.provider_usage(provider).await;
            }
            ComposerCommand::Compact => {
                return Err(invalid(
                    "Send a normal message first to establish the current provider session.",
                ));
            }
            _ => {}
        }
        let choice = input
            .choice
            .as_ref()
            .ok_or_else(|| invalid("Choose a model before sending a message."))?;
        let _write = self.write.lock().await;
        let exists = self
            .ports
            .chats
            .find_chat(input.chat_id)
            .await
            .map_err(RemoteError::failed)?
            .is_some();
        if exists {
            if self.submitted(input.chat_id, input.operation).await? {
                return Ok(RemoteSubmission::Submitted);
            }
            return Err(conflict("This chat already exists. Open it to continue."));
        }
        if let Some(project) = input.project {
            self.project(project).await?;
        }
        let settings = self.app_settings().await?;
        let permissions = settings.new_permissions();
        let execution = self
            .execution(
                choice,
                ExecutionSettings {
                    permissions,
                    ..Default::default()
                },
            )
            .await?;
        let preferences = ChatPreferences {
            project_id: input.project.map(|id| id.to_string()),
            execution,
            ..Default::default()
        };
        let chat = self
            .ports
            .chats
            .start_chat_with_entry(
                StartChatInput {
                    chat_id: input.chat_id,
                    preferences: preferences.clone(),
                    draft: draft(input.text, input.attachments),
                    title: None,
                },
                input.operation,
            )
            .await
            .map_err(RemoteError::failed)?;
        self.notify(RemoteEvent::ChatCreated(
            Box::new(chat),
            Box::new(preferences),
        ));
        self.ports.queue.resume(input.chat_id);
        Ok(RemoteSubmission::Submitted)
    }

    /// Send a reply or queue a follow-up. A repeat of the same operation changes nothing.
    pub async fn send(
        &self,
        chat: Uuid,
        operation: Uuid,
        text: String,
        attachments: Vec<Attachment>,
    ) -> Result<RemoteSubmission, RemoteError> {
        let command = check_text(&text, &attachments)?;
        if command == ComposerCommand::Usage {
            self.open_chat(chat).await?;
            return self
                .provider_usage(self.preferences(chat).await?.execution.provider)
                .await;
        }
        let _write = self.write.lock().await;
        let record = self.open_chat(chat).await?;
        if command == ComposerCommand::Compact {
            let preferences = self.preferences(chat).await?;
            if preferences.new_session
                || record.binding.as_ref().is_none_or(|binding| {
                    binding.adapter_key != preferences.execution.provider.key()
                })
            {
                return Err(invalid(
                    "Send a normal message first to establish the current provider session.",
                ));
            }
            return self
                .ports
                .queue
                .compact(chat)
                .await
                .map(|()| RemoteSubmission::Submitted)
                .map_err(|error| match error {
                    CompactError::Busy => conflict(error.to_string()),
                    other => RemoteError::failed(other),
                });
        }
        if self.submitted(chat, operation).await? {
            return Ok(RemoteSubmission::Submitted);
        }
        let cards = self.ports.live.cards(chat);
        let question = cards
            .first()
            .filter(|(_, card)| {
                card.deferred && matches!(&card.kind, InteractionKind::Questions(_))
            })
            .map(|(_, card)| card.id.clone());
        self.enqueue(chat, operation, draft(text, attachments), question)
            .await
            .map(|()| RemoteSubmission::Submitted)
    }

    pub async fn stop(&self, chat: Uuid, attempt: Uuid) -> Result<(), RemoteError> {
        self.open_chat(chat).await?;
        self.ports
            .queue
            .stop_attempt(chat, attempt)
            .await
            .map_err(queue_error)
    }

    pub async fn steer(&self, chat: Uuid, attempt: Uuid, entry: Uuid) -> Result<(), RemoteError> {
        self.open_chat(chat).await?;
        self.ports
            .queue
            .steer_attempt(chat, attempt, entry)
            .await
            .map_err(queue_error)
    }

    /// Remove a waiting message, returning its text and files to edit on the phone.
    pub async fn take(&self, chat: Uuid, entry: Uuid) -> Result<Draft, RemoteError> {
        self.open_chat(chat).await?;
        self.ports
            .queue
            .take(chat, entry)
            .await
            .map_err(queue_error)
    }

    async fn queue(&self, chat: Uuid) -> Result<MessageQueue, RemoteError> {
        self.ports
            .queue_queries
            .queue(chat)
            .await
            .map_err(RemoteError::failed)
    }

    /// Send again a message whose delivery could not be confirmed. The queue stays paused.
    pub async fn retry(&self, chat: Uuid, entry: Uuid) -> Result<(), RemoteError> {
        self.open_chat(chat).await?;
        if !self
            .queue(chat)
            .await?
            .entries
            .iter()
            .any(|e| e.id == entry && e.state == "uncertain")
        {
            return Err(queue_error(RemoteQueueError::Gone));
        }
        self.ports.queue.retry(RetryQueueInput {
            chat_id: chat,
            entry_id: entry,
        });
        Ok(())
    }

    pub async fn resume(&self, chat: Uuid) -> Result<(), RemoteError> {
        self.open_chat(chat).await?;
        let queue = self.queue(chat).await?;
        if queue.entries.iter().any(|e| e.state == "uncertain") {
            return Err(conflict("Retry or remove the uncertain message first."));
        }
        if queue.paused.is_none() {
            return Err(conflict("The queue is not paused."));
        }
        self.ports.queue.resume(chat);
        Ok(())
    }

    /// Everything a controlling phone shows beside the transcript.
    pub async fn state(&self, chat: Uuid) -> Result<RemoteChat, RemoteError> {
        let preferences = self.preferences(chat).await?;
        let run = self.run_state(chat).await?;
        let queue = self.queue(chat).await?;
        Ok(RemoteChat {
            project: preferences
                .project_id
                .as_deref()
                .and_then(|id| Uuid::parse_str(id).ok()),
            choice: choice(&preferences.execution),
            permission: preferences.execution.permission_mode(),
            paused: queue.paused.is_some(),
            queue: queue
                .entries
                .into_iter()
                .filter(|e| run.entry != Some(e.id))
                .map(|e| QueuedSummary {
                    id: e.id,
                    text: match queue.origins.get(&e.id) {
                        Some(&kind) => crate::queued_preview(kind, &e.draft.text),
                        None => e.draft.text,
                    }
                    .chars()
                    .take(500)
                    .collect(),
                    files: e.draft.attachments.into_iter().map(|a| a.name).collect(),
                    state: e.state,
                    error: e
                        .error
                        .map(|_| "Delivery failed. Review it before resuming.".into()),
                })
                .collect(),
            run,
            cards: self
                .ports
                .live
                .cards(chat)
                .into_iter()
                .map(|(token, card)| RemoteCard {
                    token,
                    mac_only: mac_only(&card),
                    card,
                })
                .collect(),
        })
    }

    /// Answer the card the phone saw, once. A card that has been answered or replaced is refused.
    pub async fn respond(
        &self,
        chat: Uuid,
        token: u64,
        answer: CardAnswer,
    ) -> Result<(), RemoteError> {
        let _write = self.write.lock().await;
        self.open_chat(chat).await?;
        let stale = || conflict("This request was already answered or has expired.");
        let card = self
            .ports
            .live
            .cards(chat)
            .into_iter()
            .find_map(|(t, card)| (t == token).then_some(card))
            .ok_or_else(stale)?;
        if answer.approved && mac_only(&card) {
            return Err(invalid("Answer this request on your Mac."));
        }
        let answers = match &card.kind {
            InteractionKind::Questions(questions) if answer.approved => {
                let known: HashSet<&str> = questions.iter().map(|q| q.id.as_str()).collect();
                if answer.answers.keys().any(|k| !known.contains(k.as_str())) {
                    return Err(invalid("Answer only the questions shown."));
                }
                for question in questions {
                    let values = answer.answers.get(&question.id);
                    let complete = values.is_some_and(|v| {
                        !v.is_empty()
                            && (question.multiple || v.len() == 1)
                            && v.iter()
                                .all(|a| !a.trim().is_empty() && a.len() <= MAX_CARD_CHARS)
                    });
                    if !complete {
                        return Err(invalid("Answer each question before continuing."));
                    }
                }
                answer.answers
            }
            _ => BTreeMap::new(),
        };
        let id = card.id.clone();
        let response = InteractionResponse {
            id: id.clone(),
            approved: answer.approved,
            answers,
            elicitation: match &card.kind {
                InteractionKind::OpenLink(_) | InteractionKind::Form(_) => {
                    Some(ElicitationReply::Decline)
                }
                _ => None,
            },
        };
        if card.deferred && AppApprovals::owns(&id) {
            // The offer is consumed under the owner's lock, so it runs at most once.
            if !self.ports.approvals.answer_offer(chat, &response) {
                return Err(stale());
            }
        } else if card.deferred {
            let taken = self.ports.live.take_deferred(chat, &id).ok_or_else(stale)?;
            if response.approved {
                let result = match taken.answer_message(&response.answers) {
                    Some(text) => {
                        self.enqueue(chat, Uuid::new_v4(), draft(text, vec![]), Some(id.clone()))
                            .await
                    }
                    None => Err(invalid("Answer each question before continuing.")),
                };
                if let Err(error) = result {
                    self.ports.live.restore_deferred(chat, taken);
                    return Err(error);
                }
            }
        } else {
            let attempt = self.run_state(chat).await?.attempt.ok_or_else(stale)?;
            let leaving =
                matches!(card.kind, InteractionKind::LeavePlan { .. }) && response.approved;
            if leaving {
                self.ports
                    .workspace
                    .leave_plan_mode(chat)
                    .await
                    .map_err(RemoteError::failed)?;
                let saved = self.preferences(chat).await?;
                self.notify(RemoteEvent::PreferencesChanged(chat, Box::new(saved)));
            }
            self.ports
                .queue
                .respond_attempt(chat, attempt, response)
                .await
                .map_err(|_| {
                    if leaving {
                        conflict("Plan mode was turned off, but the response has moved on.")
                    } else {
                        stale()
                    }
                })?;
        }
        self.notify(RemoteEvent::Resolved(chat, id));
        Ok(())
    }

    pub async fn search(
        &self,
        text: &str,
        hidden_projects: BTreeSet<Uuid>,
    ) -> Result<Vec<SearchHit>, RemoteError> {
        if text.len() > 200 {
            return Err(invalid("Search with fewer characters."));
        }
        self.ports
            .workspace
            .search_scoped(&SearchChatsInput {
                text: text.to_owned(),
                hidden_projects,
                ..Default::default()
            })
            .await
            .map_err(RemoteError::failed)
    }

    pub async fn archived(&self) -> Result<Vec<ArchivedChat>, RemoteError> {
        let chats = self
            .ports
            .chats
            .list_chats()
            .await
            .map_err(RemoteError::failed)?;
        let mut archived = Vec::new();
        for chat in chats
            .into_iter()
            .filter(|c| c.archived_at.is_some())
            .take(200)
        {
            archived.push(ArchivedChat {
                id: chat.id,
                project: self
                    .preferences(chat.id)
                    .await?
                    .project_id
                    .and_then(|id| Uuid::parse_str(&id).ok()),
                title: chat.title,
            });
        }
        Ok(archived)
    }

    /// The newest messages of an archived chat, to read.
    pub async fn archived_history(&self, chat: Uuid) -> Result<(Chat, Vec<Message>), RemoteError> {
        let chat = self.chat(chat).await?;
        if chat.archived_at.is_none() {
            return Err(conflict("This chat is no longer archived."));
        }
        let mut messages = self
            .ports
            .conversation
            .list_messages(chat.id)
            .await
            .map_err(RemoteError::failed)?;
        messages.drain(..messages.len().saturating_sub(200));
        Ok((chat, messages))
    }

    /// Copy an uploaded file into attachment storage, with the desktop's type and size limits.
    pub async fn import(&self, path: PathBuf) -> Result<Attachment, RemoteError> {
        self.ports
            .attachments
            .import(vec![path])
            .await
            .map_err(|e| invalid(e.to_string()))?
            .pop()
            .ok_or_else(|| invalid("The file could not be attached."))
    }

    pub async fn message_attachments(
        &self,
        chat: Uuid,
    ) -> Result<Vec<(Uuid, Attachment)>, RemoteError> {
        self.chat(chat).await?;
        self.ports
            .workspace
            .message_attachments(chat)
            .await
            .map_err(RemoteError::failed)
    }
}
