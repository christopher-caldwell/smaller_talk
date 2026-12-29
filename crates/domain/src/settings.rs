use crate::{ExecutionSettings, Provider};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::LazyLock,
};

pub const PROVIDERS: [Provider; 2] = [Provider::Codex, Provider::Claude];

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderPreferences {
    pub enabled: bool,
    pub executable: Option<PathBuf>,
    pub hidden_models: BTreeSet<String>,
    pub default_permissions: crate::PermissionMode,
}
impl Default for ProviderPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            executable: None,
            hidden_models: BTreeSet::new(),
            default_permissions: Default::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub instructions: crate::CustomInstructions,
    pub providers: BTreeMap<Provider, ProviderPreferences>,
    pub default_execution: Option<ExecutionSettings>,
    pub rewrite_model: Option<ExecutionSettings>,
    pub automatic_shortening: bool,
    /// The opt-in browser pane. Off by default; when off, it has no command or menu item.
    pub browser_enabled: bool,
    /// The opt-in Run button on shell code blocks. Off by default.
    pub run_commands_enabled: bool,
    /// The opt-in linked chats: agents can start and message other chats. Off by default;
    /// when off, no tools are offered and provider launches are unchanged.
    pub linked_chats_enabled: bool,
    /// The opt-in scheduled tasks: saved prompts the app runs as new chats on a cadence.
    /// Off by default; when off, no scheduler timer runs.
    pub scheduled_tasks_enabled: bool,
    /// The opt-in read-only HTTPS view for paired phones. Off by default; when off, nothing
    /// listens.
    pub mobile_access_enabled: bool,
    /// Read aloud: the installed local model, voice and pronunciations.
    pub read_aloud: crate::ReadAloudSettings,
}
impl AppSettings {
    pub fn validate(&self) -> Result<(), AppSettingsValidationError> {
        if !self.instructions.is_valid() {
            Err(AppSettingsValidationError::InvalidInstructions)
        } else if self.automatic_shortening && self.rewrite_model.is_none() {
            Err(AppSettingsValidationError::RewriteModelRequired)
        } else if !self.read_aloud.is_valid() {
            Err(AppSettingsValidationError::InvalidReadAloud)
        } else {
            Ok(())
        }
    }

    pub fn provider(&self, provider: Provider) -> &ProviderPreferences {
        static DEFAULT: LazyLock<ProviderPreferences> = LazyLock::new(ProviderPreferences::default);
        self.providers.get(&provider).unwrap_or(&DEFAULT)
    }
    pub fn visible(&self, provider: Provider, model: &str) -> bool {
        let p = self.provider(provider);
        p.enabled && !p.hidden_models.contains(model)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppSettingsValidationError {
    InvalidInstructions,
    RewriteModelRequired,
    InvalidReadAloud,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderReadiness {
    Missing,
    SignedOut,
    Ready,
    Unavailable(String),
}
impl ProviderReadiness {
    pub fn label(&self) -> &str {
        match self {
            Self::Missing => "Not installed",
            Self::SignedOut => "Sign-in required",
            Self::Ready => "Signed in",
            Self::Unavailable(_) => "Status unavailable",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApprovalAction {
    Search,
    Command,
    Files,
    Permissions,
    Tool,
    /// The app's own `ask_chat`, which has a card of its own.
    AskChat,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalField {
    pub label: String,
    pub value: String,
    pub monospace: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalPresentation {
    pub action: ApprovalAction,
    pub fields: Vec<ApprovalField>,
    pub explanation: Option<String>,
    pub raw_arguments: String,
    pub allow_label: String,
    /// Set when the request is the app's own `start_chat` tool, which has a card of its own.
    pub linked_chat: Option<Box<LinkedChatPreview>>,
}

/// What a `start_chat` approval shows: the chat it would start, in the user's terms.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinkedChatPreview {
    pub title: String,
    pub brief: String,
    /// The tool and server as the provider named them, shown under Details.
    pub tool: String,
    pub server: String,
    /// What the agent asked for, if anything; the defaults fill the rest.
    pub requested_provider: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
    /// The provider and model the new chat would actually get, once the app has worked them
    /// out. `None` until then, or if they could not be worked out.
    pub provider_label: Option<String>,
    pub model_label: Option<String>,
}

pub fn model_matches(query: &str, provider: Provider, label: &str, id: &str) -> bool {
    let text = format!("{} {label} {id}", provider.label()).to_lowercase();
    query
        .split_whitespace()
        .all(|word| text.contains(&word.to_lowercase()))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinalAnswer {
    pub message_id: uuid::Uuid,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResponseVariant {
    pub message_id: uuid::Uuid,
    pub source_hash: String,
    pub provider: Provider,
    pub model: String,
    pub prompt_version: i64,
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_registered_provider_round_trips_its_stable_key() {
        for provider in PROVIDERS {
            assert_eq!(Provider::from_key(provider.key()), Some(provider));
            assert_eq!(
                serde_json::to_value(provider).unwrap(),
                serde_json::json!(provider.key())
            );
        }
        assert_eq!(Provider::from_key("Claude"), None);
        assert_eq!(Provider::from_key(""), None);
    }
    #[test]
    fn search_matches_all_tokens_across_provider_and_identifier() {
        assert!(model_matches(
            "CLAUDE haiku",
            Provider::Claude,
            "Haiku",
            "model-1"
        ));
        assert!(!model_matches(
            "codex haiku",
            Provider::Claude,
            "Haiku",
            "model-1"
        ));
        assert!(model_matches("  ", Provider::Codex, "Anything", "x"));
    }
    #[test]
    fn hidden_and_disabled_models_are_excluded_without_losing_preferences() {
        let mut settings = AppSettings::default();
        settings
            .providers
            .entry(Provider::Claude)
            .or_default()
            .hidden_models
            .insert("hidden".into());
        assert!(!settings.visible(Provider::Claude, "hidden"));
        assert!(settings.visible(Provider::Claude, "other"));
        settings
            .providers
            .entry(Provider::Claude)
            .or_default()
            .enabled = false;
        assert!(!settings.visible(Provider::Claude, "other"));
    }
}
