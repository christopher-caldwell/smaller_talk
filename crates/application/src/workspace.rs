use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use smaller_talk_domain::*;
use uuid::Uuid;

use crate::PersistenceError;

mod errors;
pub use errors::*;

/// Each chat's current step-by-step list.
#[async_trait]
pub trait PlanStore: Send + Sync {
    async fn plan(&self, chat_id: Uuid) -> Result<ChatPlan, PersistenceError>;
    async fn save_plan(&self, chat_id: Uuid, plan: &ChatPlan) -> Result<(), PersistenceError>;
}

/// Each chat's delegated runs.
#[async_trait]
pub trait DelegationStore: Send + Sync {
    async fn delegations(&self, chat_id: Uuid) -> Result<ChatDelegations, PersistenceError>;
    async fn save_delegations(
        &self,
        chat_id: Uuid,
        delegations: &ChatDelegations,
    ) -> Result<(), PersistenceError>;
}

#[async_trait]
pub trait WorkspaceQueries: Send + Sync {
    async fn project_activity(
        &self,
    ) -> Result<std::collections::BTreeMap<Uuid, chrono::DateTime<chrono::Utc>>, PersistenceError>;
    async fn search_scoped(
        &self,
        input: &SearchChatsInput,
    ) -> Result<Vec<SearchHit>, PersistenceError>;
    async fn chat_previews(&self) -> Result<Vec<(Uuid, String)>, PersistenceError>;
    async fn last_turn(&self, chat_id: Uuid) -> Result<Option<TurnSummary>, PersistenceError>;
    async fn accepted_turn_inputs(
        &self,
        chat_id: Uuid,
        original_message_id: Uuid,
    ) -> Result<Vec<Uuid>, PersistenceError>;
    async fn list_projects(&self) -> Result<Vec<Project>, PersistenceError>;
    async fn preferences(&self, chat_id: Uuid) -> Result<ChatPreferences, PersistenceError>;
    async fn draft(&self, chat_id: Uuid) -> Result<Draft, PersistenceError>;
    async fn session(&self) -> Result<SessionState, PersistenceError>;
    async fn search(&self, query: &str) -> Result<Vec<SearchHit>, PersistenceError>;
    async fn message_attachments(
        &self,
        chat_id: Uuid,
    ) -> Result<Vec<(Uuid, Attachment)>, PersistenceError>;
    async fn attachment_references(&self) -> Result<Vec<PathBuf>, PersistenceError>;
}

#[async_trait]
pub trait WorkspaceWrites: Send + Sync {
    async fn recover_interrupted_turns(&self) -> Result<(), PersistenceError>;
    async fn save_project(&self, project: &Project) -> Result<(), PersistenceError>;
    async fn remove_project(&self, id: Uuid) -> Result<bool, PersistenceError>;
    async fn save_preferences(
        &self,
        chat_id: Uuid,
        preferences: &ChatPreferences,
    ) -> Result<bool, PersistenceError>;
    /// Turn off Plan mode without rewriting any other stored preference, such as the
    /// session flags a running turn updates.
    async fn leave_plan_mode(&self, chat_id: Uuid) -> Result<bool, PersistenceError>;
    /// Record that the chat's provider session runs in `workspace`. Changes only
    /// `binding_workspace` and `new_session`, so a concurrent preferences save is kept.
    async fn record_session_workspace(
        &self,
        chat_id: Uuid,
        workspace: &std::path::Path,
    ) -> Result<bool, PersistenceError>;
    /// Require the next turn to start a new provider session. Changes only `new_session`.
    async fn require_new_session(&self, chat_id: Uuid) -> Result<bool, PersistenceError>;
    async fn save_draft(&self, chat_id: Uuid, draft: &Draft) -> Result<(), PersistenceError>;
    async fn save_session(&self, session: &SessionState) -> Result<(), PersistenceError>;
    async fn save_message_attachments(
        &self,
        message_id: Uuid,
        attachments: &[Attachment],
    ) -> Result<(), PersistenceError>;
    async fn save_turn_input(&self, turn: Uuid, message: Uuid) -> Result<(), PersistenceError>;
    async fn save_turn(&self, turn: &TurnRecord) -> Result<(), PersistenceError>;
}

#[async_trait]
pub trait AcceptedInputWrites: Send + Sync {
    /// Persist the assistant segment and accepted user input as one atomic mutation.
    /// A steering turn associates a message with the turn for replay on retry.
    async fn persist_accepted_input(
        &self,
        assistant: Option<crate::NewMessage>,
        user: crate::NewMessage,
        attachments: &[Attachment],
        skills: &[SkillMention],
        steering_turn: Option<Uuid>,
    ) -> Result<(Option<Message>, Message), PersistenceError>;
}

/// Paths inside attachment storage for a PNG and its thumbnail that the caller writes itself,
/// so a generated image is neither copied nor decoded again on the way in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageSlot {
    pub id: String,
    pub path: PathBuf,
    pub preview_path: PathBuf,
}

/// The per-image size limit `AttachmentStorage::import` enforces.
pub const IMAGE_ATTACHMENT_LIMIT: u64 = 10 * 1024 * 1024;

impl ImageSlot {
    /// The attachment for this slot once its PNG is written.
    pub fn into_attachment(self, name: String) -> Result<Attachment, crate::ExecutionError> {
        let byte_len = std::fs::metadata(&self.path)
            .map_err(|e| crate::ExecutionError::with_source("Could not read the image", e))?
            .len();
        if byte_len > IMAGE_ATTACHMENT_LIMIT {
            return Err(crate::ExecutionError::new(format!(
                "{name} exceeds the {} MiB image limit",
                IMAGE_ATTACHMENT_LIMIT / 1024 / 1024
            )));
        }
        Ok(Attachment {
            id: self.id,
            name,
            path: self.path,
            mime_type: "image/png".into(),
            byte_len,
            preview_path: Some(self.preview_path),
        })
    }
}

#[async_trait]
pub trait AttachmentStorage: Send + Sync {
    async fn import(&self, paths: Vec<PathBuf>) -> Result<Vec<Attachment>, crate::ExecutionError>;
    /// Reserve an `ImageSlot`; `None` when this storage cannot hand out paths.
    fn reserve_png(&self) -> Option<ImageSlot> {
        None
    }
    async fn collect_unreferenced(
        &self,
        referenced: Vec<PathBuf>,
    ) -> Result<(), crate::ExecutionError>;
}

pub struct WorkspaceService {
    queries: Arc<dyn WorkspaceQueries>,
    writes: Arc<dyn WorkspaceWrites>,
}

impl WorkspaceService {
    pub fn new(queries: Arc<dyn WorkspaceQueries>, writes: Arc<dyn WorkspaceWrites>) -> Self {
        Self { queries, writes }
    }
    pub async fn project_activity(
        &self,
    ) -> Result<std::collections::BTreeMap<Uuid, chrono::DateTime<chrono::Utc>>, ListProjectsError>
    {
        Ok(self.queries.project_activity().await?)
    }
    pub async fn search_scoped(
        &self,
        input: &SearchChatsInput,
    ) -> Result<Vec<SearchHit>, SearchChatsError> {
        Ok(self.queries.search_scoped(input).await?)
    }
    pub async fn list_projects(&self) -> Result<Vec<Project>, ListProjectsError> {
        Ok(self.queries.list_projects().await?)
    }
    pub async fn preferences(&self, id: Uuid) -> Result<ChatPreferences, LoadChatPreferencesError> {
        Ok(self.queries.preferences(id).await?)
    }
    pub async fn draft(&self, id: Uuid) -> Result<Draft, LoadDraftError> {
        Ok(self.queries.draft(id).await?)
    }
    pub async fn session(&self) -> Result<SessionState, LoadSessionError> {
        Ok(self.queries.session().await?)
    }
    pub async fn chat_previews(&self) -> Result<Vec<(Uuid, String)>, ListChatPreviewsError> {
        Ok(self.queries.chat_previews().await?)
    }
    pub async fn search(&self, text: &str) -> Result<Vec<SearchHit>, SearchChatsError> {
        Ok(self.queries.search(text).await?)
    }
    pub async fn message_attachments(
        &self,
        id: Uuid,
    ) -> Result<Vec<(Uuid, Attachment)>, ListMessageAttachmentsError> {
        Ok(self.queries.message_attachments(id).await?)
    }
    pub async fn attachment_references(
        &self,
    ) -> Result<Vec<PathBuf>, ListAttachmentReferencesError> {
        Ok(self.queries.attachment_references().await?)
    }
    pub async fn last_turn(&self, id: Uuid) -> Result<Option<TurnSummary>, LoadLastTurnError> {
        Ok(self.queries.last_turn(id).await?)
    }
    pub async fn save_draft(&self, id: Uuid, draft: &Draft) -> Result<(), SaveDraftError> {
        Ok(self.writes.save_draft(id, draft).await?)
    }
    pub async fn save_session(&self, session: &SessionState) -> Result<(), SaveSessionError> {
        Ok(self.writes.save_session(session).await?)
    }
    pub async fn recover_interrupted_turns(&self) -> Result<(), RecoverInterruptedTurnsError> {
        Ok(self.writes.recover_interrupted_turns().await?)
    }
    pub async fn save_project(&self, mut project: Project) -> Result<Project, SaveProjectError> {
        project.name = project.name.trim().to_owned();
        if project.name.is_empty() {
            return Err(SaveProjectError::EmptyName);
        }
        if let Some(folder) = &project.folder {
            if !folder.is_dir() {
                return Err(SaveProjectError::MissingFolder(
                    folder.display().to_string(),
                ));
            }
            project.folder = Some(folder.canonicalize().map_err(PersistenceError::new)?);
        }
        self.writes.save_project(&project).await?;
        Ok(project)
    }
    pub async fn remove_project(&self, id: Uuid) -> Result<(), RemoveProjectError> {
        if self.writes.remove_project(id).await? {
            Ok(())
        } else {
            Err(RemoveProjectError::NotFound)
        }
    }
    pub async fn save_preferences(
        &self,
        chat_id: Uuid,
        mut preferences: ChatPreferences,
    ) -> Result<(), SaveChatPreferencesError> {
        if let Some(id) = &preferences.project_id
            && !self
                .queries
                .list_projects()
                .await?
                .iter()
                .any(|p| p.id.to_string() == *id)
        {
            return Err(SaveChatPreferencesError::NotFound);
        }
        let old = self.queries.preferences(chat_id).await?;
        if old.execution.provider != preferences.execution.provider
            || old.project_id != preferences.project_id
            || (preferences.execution.permission_mode() == PermissionMode::ProviderDefault
                && old.execution.permission_mode() != PermissionMode::ProviderDefault)
        {
            preferences.new_session = true;
        }
        if self.writes.save_preferences(chat_id, &preferences).await? {
            Ok(())
        } else {
            Err(SaveChatPreferencesError::NotFound)
        }
    }
    /// Approving a request to leave Plan mode happens during a turn, after the turn may have
    /// recorded its new native session, so only the Plan-mode setting is written.
    pub async fn leave_plan_mode(&self, chat_id: Uuid) -> Result<(), SaveChatPreferencesError> {
        if self.writes.leave_plan_mode(chat_id).await? {
            Ok(())
        } else {
            Err(SaveChatPreferencesError::NotFound)
        }
    }
}
