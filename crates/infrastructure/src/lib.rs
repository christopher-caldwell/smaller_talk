mod attachments;
mod catalog;
mod claude;
mod codex;
mod elicitation;
mod extension;
mod usage;
pub use extension::{Backoff, ExtensionConfig, ExtensionSupervisor, Failure};
mod packages;
mod provider;
pub use packages::{
    ARCHIVE_ASSET, ChatBinding, Fetch, HttpsFetch, KEY_ASSET, Launches, Manifest, Manual,
    ManualChat, ManualPanel, PackageSource, PackageState, Packages, Record, Review,
    SIGNATURE_ASSET, Setting, SettingKind, Staged, fingerprint, is_executable,
};
mod panel;
pub use panel::{
    PanelConversation, PanelEvent, PanelIcon, PanelManifest, PanelProcess, discover_panels,
    loopback_url,
};
mod acp;
mod gemini;
mod live_processes;
mod opencode;

pub use attachments::LocalAttachments;
pub use catalog::AgentRouter;
pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;

/// A provider's own install locations, searched after `PATH` and `~/.local/bin`.
pub fn installed_executable(
    provider: smaller_talk_domain::Provider,
    home: &std::path::Path,
) -> Option<std::path::PathBuf> {
    match provider {
        smaller_talk_domain::Provider::Codex => codex::installed_executable(home),
        smaller_talk_domain::Provider::Claude | smaller_talk_domain::Provider::Gemini => None,
        smaller_talk_domain::Provider::OpenCode => opencode::installed_executable(home),
    }
}

mod steering;

mod linked_chats;
pub use linked_chats::LinkedChatServer;

mod approvals;

mod repository;
pub use repository::GitRepositoryReader;

mod runner;
pub use runner::{Environment, PtyCommandRunner, capture_environment};

mod rewriting;
pub use rewriting::CliTextGenerator;

mod skills;
pub use skills::SkillLocations;

mod diagnostics;
pub use diagnostics::{LocalDiagnostics, LocalDiagnosticsConfig};

#[cfg(feature = "testing")]
pub mod testing;
