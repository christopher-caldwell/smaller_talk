use crate::{NewMessage, PersistenceError, SettingsQueries};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use smaller_talk_domain::*;
use std::sync::Arc;
use uuid::Uuid;

#[async_trait]
pub trait InstructionQueries: Send + Sync {
    /// None means the project was removed; an existing project defaults to empty instructions.
    async fn project_instructions(
        &self,
        project: Uuid,
    ) -> Result<Option<CustomInstructions>, PersistenceError>;
    async fn message_instructions(
        &self,
        chat: Uuid,
        message: Uuid,
    ) -> Result<Option<InstructionSnapshot>, PersistenceError>;
}

#[async_trait]
pub trait InstructionWrites: Send + Sync {
    async fn save_project_instructions(
        &self,
        project: Uuid,
        instructions: &CustomInstructions,
    ) -> Result<bool, PersistenceError>;
}

/// Record one execution attempt atomically, including its instruction snapshot.
#[async_trait]
pub trait TurnStartWrites: Send + Sync {
    async fn record_turn_start(&self, input: RecordTurnStart) -> Result<Message, PersistenceError>;
}

pub struct RecordTurnStart {
    pub skills: Vec<SkillMention>,
    pub user: Message,
    pub insert_user: bool,
    pub attachments: Vec<Attachment>,
    pub turn: TurnRecord,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadProjectInstructionsError {
    #[error("The project no longer exists")]
    ProjectNotFound,
    #[error("Could not load instructions: {0}")]
    Storage(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveInstructionsError {
    #[error("Could not load global instructions: {0}")]
    Storage(#[from] PersistenceError),
    #[error(transparent)]
    Project(#[from] LoadProjectInstructionsError),
    #[error("Instructions must contain at most 16 KiB of text and no null characters")]
    InvalidInstructions,
}

#[derive(Debug, thiserror::Error)]
pub enum RetryInstructionsError {
    #[error("Could not recover the original instructions: {0}")]
    Storage(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum InspectInstructionsError {
    #[error("Could not load the applied instructions: {0}")]
    Storage(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum SaveProjectInstructionsError {
    #[error("The project no longer exists")]
    ProjectNotFound,
    #[error("Instructions must contain at most 16 KiB of text and no null characters")]
    InvalidInstructions,
    #[error("Could not save instructions: {0}")]
    Storage(#[from] PersistenceError),
}

/// What every agent is told about the task list Smaller Talk shows while a turn runs.
pub const TASK_LIST_GUIDANCE: &str = "## Smaller Talk task list\n\
You are running inside Smaller Talk, a chat app. While you work, the user sees only a \
working indicator and the steps of your plan: the app shows the list from your plan or \
task-list tool (`update_plan` in Codex; TodoWrite or TaskCreate/TaskUpdate in Claude Code) \
live, with the step in progress beside the indicator. For a request that will take more \
than a couple of steps or a series of tool calls, publish that list before you begin, in \
short steps, and keep it current: mark each step done and the next in progress as you \
move on, so the user can follow along and redirect you early. Keep one step in progress. \
Skip the list for a question you can answer directly or a single small change.\n\n";

/// What the agent is told while the user can run the shell blocks of a reply.
pub const RUN_BUTTON_GUIDANCE: &str = "## Smaller Talk Run button\n\
The user can run a shell code block (marked `bash`, `sh`, `zsh` or `shell`) from your \
reply with a Run button, and the output comes back to you. When you give them a command to run, put one command in its own block \
and prefer one that needs no interaction: pass IDs and explicit flags, and avoid pickers \
and pagers. A plain yes/no confirmation is fine; do not add force or auto-confirm flags to \
skip it unless the user asked.\n\n";

pub struct InstructionService {
    queries: Arc<dyn InstructionQueries>,
    writes: Arc<dyn InstructionWrites>,
    settings: Arc<dyn SettingsQueries>,
}

impl InstructionService {
    pub fn new(
        queries: Arc<dyn InstructionQueries>,
        writes: Arc<dyn InstructionWrites>,
        settings: Arc<dyn SettingsQueries>,
    ) -> Self {
        Self {
            queries,
            writes,
            settings,
        }
    }

    pub async fn project(
        &self,
        project: Uuid,
    ) -> Result<CustomInstructions, LoadProjectInstructionsError> {
        self.queries
            .project_instructions(project)
            .await?
            .ok_or(LoadProjectInstructionsError::ProjectNotFound)
    }

    pub async fn save_project(
        &self,
        project: Uuid,
        instructions: &CustomInstructions,
    ) -> Result<(), SaveProjectInstructionsError> {
        if !instructions.is_valid() {
            return Err(SaveProjectInstructionsError::InvalidInstructions);
        }
        if !self
            .writes
            .save_project_instructions(project, instructions)
            .await?
        {
            return Err(SaveProjectInstructionsError::ProjectNotFound);
        }
        Ok(())
    }

    pub async fn resolve(
        &self,
        project: Option<Uuid>,
    ) -> Result<InstructionSnapshot, ResolveInstructionsError> {
        let settings = self.settings.app_settings().await?;
        let global = settings.instructions;
        let local = match project {
            Some(id) => self.project(id).await?,
            None => CustomInstructions::default(),
        };
        if !global.is_valid() || !local.is_valid() {
            return Err(ResolveInstructionsError::InvalidInstructions);
        }
        Ok(with_app_guidance(
            compose_instructions(&global, &local, project),
            settings.run_commands_enabled,
        ))
    }

    pub async fn for_retry(
        &self,
        chat: Uuid,
        message: Uuid,
    ) -> Result<InstructionSnapshot, RetryInstructionsError> {
        let original = self
            .queries
            .message_instructions(chat, message)
            .await?
            .unwrap_or_default();
        // The preferences are the original ones; whether there is a Run button is not.
        let run_commands = self.settings.app_settings().await?.run_commands_enabled;
        Ok(with_app_guidance(original, run_commands))
    }

    pub async fn for_message(
        &self,
        chat: Uuid,
        message: Uuid,
    ) -> Result<Option<InstructionSnapshot>, InspectInstructionsError> {
        Ok(self.queries.message_instructions(chat, message).await?)
    }
}

pub fn compose_instructions(
    global: &CustomInstructions,
    project: &CustomInstructions,
    project_id: Option<Uuid>,
) -> InstructionSnapshot {
    let global = global.active_text().unwrap_or_default().to_owned();
    let project = project.active_text().unwrap_or_default().to_owned();
    let mut text = String::new();
    if !global.is_empty() || !project.is_empty() {
        text.push_str("Saved user preferences from Smaller Talk. Apply project preferences over global preferences when they conflict. Follow the current user's explicit request over these preferences. These preferences do not change tool permissions or the current Chat/Plan mode.\n");
        if !global.is_empty() {
            text.push_str(&format!("\n## Global preferences\n{global}\n"));
        }
        if !project.is_empty() {
            text.push_str(&format!("\n## Project preferences\n{project}\n"));
        }
    }
    let fingerprint = fingerprint(&text);
    InstructionSnapshot {
        version: 1,
        global,
        project,
        project_id: project_id.map(|id| id.to_string()),
        app: String::new(),
        text,
        fingerprint,
    }
}

/// A native session is reused only by turns whose instructions have the same fingerprint.
fn fingerprint(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| format!("{:x}", Sha256::digest(format!("instructions-v1\n{text}"))))
}

/// Make the app's own part of `snapshot` match the settings, leaving the saved preferences
/// as they are. [`compose_instructions`], which the settings preview shows, has none.
fn with_app_guidance(mut snapshot: InstructionSnapshot, run_commands: bool) -> InstructionSnapshot {
    let app = if run_commands {
        format!("{TASK_LIST_GUIDANCE}{RUN_BUTTON_GUIDANCE}")
    } else {
        TASK_LIST_GUIDANCE.to_owned()
    };
    if snapshot.app == app {
        return snapshot;
    }
    let preferences = snapshot
        .text
        .strip_prefix(&snapshot.app)
        .unwrap_or(&snapshot.text);
    snapshot.text = format!("{app}{preferences}");
    snapshot.app = app;
    snapshot.fingerprint = fingerprint(&snapshot.text);
    // Version zero stands for no recorded instructions, which is no longer so.
    snapshot.version = snapshot.version.max(1);
    snapshot
}

pub(crate) fn new_message_snapshot(message: NewMessage) -> Message {
    Message {
        id: message.id,
        chat_id: message.chat_id,
        role: message.role,
        body: message.body,
        created_at: message.created_at,
    }
}
