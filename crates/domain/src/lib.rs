use chrono::{DateTime, Utc};
use uuid::Uuid;

mod elicitation;
pub use elicitation::*;
mod extension;
pub use extension::*;
mod workspace;
pub use workspace::*;
mod settings;
pub use settings::*;
mod speech;
pub use speech::*;
mod repository;
pub use repository::*;
mod instructions;
pub use instructions::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chat {
    pub id: Uuid,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub binding: Option<ExecutionBinding>,
    pub archived_at: Option<DateTime<Utc>>,
}

mod navigation;
pub use navigation::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionBinding {
    pub adapter_key: String,
    pub native_session_id: String,
    pub instructions_fingerprint: Option<String>,
}

impl ExecutionBinding {
    pub fn matches_session(
        &self,
        preferences: &ChatPreferences,
        workspace: &std::path::Path,
        instructions: &InstructionSnapshot,
    ) -> bool {
        !preferences.new_session
            && self.adapter_key == preferences.execution.provider.key()
            && self.instructions_fingerprint == instructions.fingerprint
            && preferences
                .binding_workspace
                .as_deref()
                .is_none_or(|old| old == workspace)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Message {
    pub id: Uuid,
    pub chat_id: Uuid,
    pub role: MessageRole,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageRole {
    User,
    Assistant,
}

mod skills;
pub use skills::*;
mod plan;
pub use plan::*;
mod delegation;
pub use delegation::*;
mod links;
pub use links::*;
mod schedules;
pub use schedules::*;
