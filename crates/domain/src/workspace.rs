use crate::ApprovalPresentation;
use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Codex,
    Claude,
    #[serde(rename = "opencode")]
    OpenCode,
    Gemini,
}

/// What the app needs to know about a provider without talking to its CLI. Its native
/// protocol, readiness check and events belong to its infrastructure adapter.
struct ProviderInfo {
    key: &'static str,
    label: &'static str,
    executable: &'static str,
    permissions: &'static [PermissionMode],
    skill_limit: Option<usize>,
    plan_mode: bool,
    /// Off means a new installation and an upgrade both leave it for the user to turn on.
    enabled_by_default: bool,
    /// Whether readiness proves a sign-in, or only that the CLI can run.
    checks_sign_in: bool,
    executable_variable: &'static str,
    sign_in_command: &'static str,
}

const CODEX: ProviderInfo = ProviderInfo {
    key: "codex",
    label: "Codex",
    executable: "codex",
    permissions: &PermissionMode::ALL,
    skill_limit: None,
    plan_mode: true,
    enabled_by_default: true,
    checks_sign_in: true,
    executable_variable: "SMALLER_TALK_CODEX_BIN",
    sign_in_command: "codex login",
};

const CLAUDE: ProviderInfo = ProviderInfo {
    key: "claude",
    label: "Claude",
    executable: "claude",
    permissions: &PermissionMode::ALL,
    skill_limit: Some(1),
    plan_mode: true,
    enabled_by_default: true,
    checks_sign_in: true,
    executable_variable: "SMALLER_TALK_CLAUDE_BIN",
    sign_in_command: "claude auth login",
};

const OPENCODE: ProviderInfo = ProviderInfo {
    key: "opencode",
    label: "OpenCode",
    executable: "opencode",
    permissions: &[
        PermissionMode::ProviderDefault,
        PermissionMode::Supervised,
        PermissionMode::FullAccess,
    ],
    skill_limit: Some(1),
    plan_mode: false,
    enabled_by_default: false,
    checks_sign_in: false,
    executable_variable: "SMALLER_TALK_OPENCODE_BIN",
    sign_in_command: "opencode auth login",
};

const GEMINI: ProviderInfo = ProviderInfo {
    key: "gemini",
    label: "Gemini",
    executable: "agy",
    permissions: &[PermissionMode::ProviderDefault],
    skill_limit: Some(1),
    plan_mode: true,
    enabled_by_default: false,
    checks_sign_in: false,
    executable_variable: "SMALLER_TALK_GEMINI_BIN",
    sign_in_command: "agy",
};

impl Provider {
    const fn info(self) -> &'static ProviderInfo {
        match self {
            Self::Codex => &CODEX,
            Self::Claude => &CLAUDE,
            Self::OpenCode => &OPENCODE,
            Self::Gemini => &GEMINI,
        }
    }
    /// The stable name in saved data, tool schemas and remote requests.
    pub fn key(self) -> &'static str {
        self.info().key
    }
    pub fn executable_name(self) -> &'static str {
        self.info().executable
    }
    pub fn from_key(key: &str) -> Option<Self> {
        crate::PROVIDERS.into_iter().find(|p| p.key() == key)
    }
    pub fn label(self) -> &'static str {
        self.info().label
    }
    /// The permission modes a person can choose for this provider.
    pub fn supported_permissions(self) -> &'static [PermissionMode] {
        self.info().permissions
    }
    /// An unsupported mode falls back to the strictest selectable app mode, or provider policy.
    pub fn nearest_permission(self, mode: PermissionMode) -> PermissionMode {
        if self.supported_permissions().contains(&mode) {
            mode
        } else if self
            .supported_permissions()
            .contains(&PermissionMode::Supervised)
        {
            PermissionMode::Supervised
        } else {
            PermissionMode::ProviderDefault
        }
    }
    /// How many different skills one message may name, if the provider limits it.
    pub fn explicit_skill_limit(self) -> Option<usize> {
        self.info().skill_limit
    }
    /// Why a message with too many skills is refused, for a provider with a limit.
    pub fn skill_limit_message(self) -> Option<String> {
        self.explicit_skill_limit().map(|limit| match limit {
            1 => format!("{} supports one explicit skill per message", self.label()),
            n => format!("{} supports {n} explicit skills per message", self.label()),
        })
    }
    pub fn supports_plan_mode(self) -> bool {
        self.info().plan_mode
    }
    pub fn enabled_by_default(self) -> bool {
        self.info().enabled_by_default
    }
    pub fn readiness_label(self, readiness: &crate::ProviderReadiness) -> &str {
        match readiness {
            crate::ProviderReadiness::Ready if !self.info().checks_sign_in => "Available",
            other => other.label(),
        }
    }
    /// The environment variable that overrides the executable path.
    pub fn executable_variable(self) -> &'static str {
        self.info().executable_variable
    }
    pub fn sign_in_command(self) -> &'static str {
        self.info().sign_in_command
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExecutionSettings {
    pub provider: Provider,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub plan_mode: bool,
    /// Each conversation remembers its choice separately for each provider.
    #[serde(default)]
    pub permissions: BTreeMap<Provider, PermissionMode>,
}

impl ExecutionSettings {
    pub fn permission_mode(&self) -> PermissionMode {
        self.permissions
            .get(&self.provider)
            .copied()
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    #[default]
    ProviderDefault,
    Supervised,
    AcceptEdits,
    Auto,
    FullAccess,
}

impl PermissionMode {
    pub const ALL: [Self; 5] = [
        Self::ProviderDefault,
        Self::Supervised,
        Self::AcceptEdits,
        Self::Auto,
        Self::FullAccess,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ProviderDefault => "Provider default",
            Self::Supervised => "Supervised",
            Self::AcceptEdits => "Auto-accept edits",
            Self::Auto => "Auto",
            Self::FullAccess => "Full access",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ProviderDefault => "Use the provider's own permission settings.",
            Self::Supervised => "Ask before commands and file changes.",
            Self::AcceptEdits => "Allow file edits; other actions can require approval.",
            Self::Auto => "Let the provider review routine actions automatically.",
            Self::FullAccess => "Allow commands and edits without routine approvals.",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub folder: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatPreferences {
    pub project_id: Option<String>,
    pub execution: ExecutionSettings,
    pub binding_workspace: Option<PathBuf>,
    /// A settings change invalidates the old session even when switched back before sending.
    pub new_session: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub mime_type: String,
    pub byte_len: u64,
    #[serde(default)]
    pub preview_path: Option<PathBuf>,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.mime_type.starts_with("image/")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PanelContext {
    pub id: String,
    pub source: String,
    pub title: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panel_context: Vec<PanelContext>,
    #[serde(default)]
    pub skills: Vec<crate::SkillMention>,
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub selection_start: usize,
    pub selection_end: usize,
}

/// The saved transcript index of a chat that was following its newest reply.
pub const FOLLOW_LATEST: usize = usize::MAX;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    #[serde(default)]
    pub navigation: crate::NavigationPreferences,
    pub open_tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub sidebar_collapsed: bool,
    /// Message index plus offset within the message, independent of window size.
    /// [`FOLLOW_LATEST`] as the index means the newest reply, however many there are.
    pub scroll_positions: BTreeMap<String, (usize, f32)>,
    /// One reusable, unsent conversation; it is not part of saved chat history.
    #[serde(default)]
    pub new_chat: Option<NewChatDraft>,
    #[serde(default)]
    pub pane_layout: Option<PaneLayout>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneLayout {
    pub root: PaneNode,
    pub focused: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneAxis {
    Row,
    Column,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneNode {
    Pane {
        id: u64,
        chat: Option<Uuid>,
    },
    Split {
        id: u64,
        axis: PaneAxis,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NewChatDraft {
    pub id: String,
    pub preferences: ChatPreferences,
    pub draft: Draft,
    /// Allows restart recovery if the first send committed before the UI acknowledged it.
    pub submitted: Option<Draft>,
}

impl NewChatDraft {
    pub fn remaining_draft(&self) -> Draft {
        let mut remaining = self.draft.clone();
        if let Some(submitted) = &self.submitted {
            if remaining.text == submitted.text && remaining.skills == submitted.skills {
                remaining.text.clear();
                remaining.skills.clear();
                remaining.selection_start = 0;
                remaining.selection_end = 0;
            }
            remaining
                .panel_context
                .retain(|item| !submitted.panel_context.contains(item));
            remaining
                .attachments
                .retain(|file| !submitted.attachments.iter().any(|sent| sent.id == file.id));
        }
        remaining
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchHit {
    pub chat_id: Uuid,
    pub title: String,
    pub project: Option<String>,
    pub message_id: Option<Uuid>,
    pub excerpt: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelCapability {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
    /// Whether discovery can rule out a level before opening the selected native session.
    pub efforts_known: bool,
    pub default_effort: Option<String>,
    pub images: bool,
    pub is_default: bool,
}

impl ModelCapability {
    pub fn allows_effort(&self, effort: &str) -> bool {
        !self.efforts_known || self.efforts.iter().any(|level| level == effort)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderCapabilities {
    pub provider: Provider,
    pub models: Vec<ModelCapability>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Activity {
    Compacting,
    Starting,
    /// A new provider process is waiting for its tool servers before it takes the message.
    Connecting,
    Working,
    Thinking,
    Responding,
    Waiting,
}

impl Activity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compacting => "Compacting…",
            Self::Starting => "Starting…",
            Self::Connecting => "Connecting tools…",
            Self::Working => "Working…",
            Self::Thinking => "Thinking…",
            Self::Responding => "Responding…",
            Self::Waiting => "Waiting for you",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Question {
    pub id: String,
    pub prompt: String,
    pub options: Vec<String>,
    pub multiple: bool,
    pub secret: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InteractionKind {
    Approval(ApprovalPresentation),
    Questions(Vec<Question>),
    LeavePlan {
        detail: String,
    },
    /// An MCP server asks the user to finish a step in their browser.
    OpenLink(crate::LinkRequest),
    /// An MCP server asks the user to fill in a flat form.
    Form(crate::FormRequest),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Interaction {
    pub id: String,
    pub title: String,
    pub kind: InteractionKind,
    /// The provider asked without waiting for a reply. The turn continues, and the answer is
    /// sent as the user's next message instead of a response to the provider.
    pub deferred: bool,
}

impl Interaction {
    /// The next user message that answers deferred questions, or `None` until every question
    /// has an answer. A lone question is answered by its value alone.
    pub fn answer_message(&self, answers: &BTreeMap<String, Vec<String>>) -> Option<String> {
        let InteractionKind::Questions(questions) = &self.kind else {
            return None;
        };
        let answered = questions
            .iter()
            .map(|question| {
                let values = answers
                    .get(&question.id)
                    .filter(|values| !values.is_empty())?;
                Some((question.prompt.as_str(), values.join(", ")))
            })
            .collect::<Option<Vec<_>>>()?;
        match answered.as_slice() {
            [] => None,
            [(_, answer)] => Some(answer.clone()),
            many => Some(
                many.iter()
                    .map(|(prompt, answer)| format!("{prompt}\n{answer}"))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
        }
    }

    pub fn answered_questions(&self, response: &InteractionResponse) -> Option<String> {
        let InteractionKind::Questions(questions) = &self.kind else {
            return None;
        };
        if !response.approved {
            return None;
        }
        let answers = questions
            .iter()
            .filter_map(|question| {
                let values = response
                    .answers
                    .get(&question.id)
                    .filter(|values| !values.is_empty())?;
                Some(if question.secret {
                    "[Private answer]".to_owned()
                } else {
                    values.join(", ")
                })
            })
            .collect::<Vec<_>>();
        (!answers.is_empty()).then(|| answers.join("\n\n"))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InteractionResponse {
    pub id: String,
    pub approved: bool,
    pub answers: BTreeMap<String, Vec<String>>,
    /// The answer to an MCP server's request. It never comes from `approved`.
    pub elicitation: Option<crate::ElicitationReply>,
}

#[derive(Clone, Debug)]
pub struct TurnRecord {
    pub instructions: crate::InstructionSnapshot,
    pub id: Uuid,
    pub chat_id: Uuid,
    pub user_message_id: Uuid,
    pub settings: ExecutionSettings,
    pub workspace: PathBuf,
    pub status: String,
    pub error: Option<String>,
    /// The last assistant message of a successful turn; set only when the turn completes.
    pub completed_message_id: Option<Uuid>,
    pub completed_at_ms: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct TurnSummary {
    pub user_message_id: Uuid,
    pub status: String,
    pub error: Option<String>,
}

/// Unsent content owned by the durable queue, not by conversation history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueuedMessage {
    pub id: uuid::Uuid,
    pub chat_id: uuid::Uuid,
    pub draft: Draft,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MessageQueue {
    pub active_entry: Option<uuid::Uuid>,
    pub steer_available: bool,
    pub entries: Vec<QueuedMessage>,
    /// The entries an agent wrote, from their stored origins; their text is not the user's.
    pub origins: std::collections::HashMap<uuid::Uuid, crate::OriginKind>,
    pub paused: Option<String>,
}

pub const MAX_QUEUED_MESSAGES: u64 = 100;

/// Authoritative queue occupancy used by the enqueue policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueCapacity {
    pub queued: u64,
}
impl QueueCapacity {
    pub fn can_enqueue(self) -> bool {
        self.queued < MAX_QUEUED_MESSAGES
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;

    fn deferred(questions: &[(&str, &str)]) -> Interaction {
        Interaction {
            id: "call_1".into(),
            title: "A question".into(),
            kind: InteractionKind::Questions(
                questions
                    .iter()
                    .map(|(id, prompt)| Question {
                        id: (*id).into(),
                        prompt: (*prompt).into(),
                        options: vec![],
                        multiple: false,
                        secret: false,
                    })
                    .collect(),
            ),
            deferred: true,
        }
    }

    #[test]
    fn deferred_answers_become_the_next_message_once_complete() {
        let one = deferred(&[("q", "Install now?")]);
        let mut answers = BTreeMap::new();
        assert_eq!(one.answer_message(&answers), None);
        answers.insert("q".to_owned(), vec!["Install the update now".to_owned()]);
        assert_eq!(
            one.answer_message(&answers).as_deref(),
            Some("Install the update now")
        );

        let two = deferred(&[("a", "Color?"), ("b", "Size?")]);
        answers = BTreeMap::from([("a".to_owned(), vec!["Blue".to_owned()])]);
        assert_eq!(
            two.answer_message(&answers),
            None,
            "every question needs an answer"
        );
        answers.insert(
            "b".to_owned(),
            vec!["Small".to_owned(), "Medium".to_owned()],
        );
        assert_eq!(
            two.answer_message(&answers).as_deref(),
            Some("Color?\nBlue\n\nSize?\nSmall, Medium")
        );
    }
}
