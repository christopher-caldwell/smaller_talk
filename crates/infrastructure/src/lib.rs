mod attachments;
mod catalog;
mod claude;
mod codex;
mod elicitation;
mod extension;
pub use extension::{Backoff, ExtensionConfig, ExtensionSupervisor, Failure};
mod packages;
pub use packages::{
    ARCHIVE_ASSET, ChatBinding, Fetch, HttpsFetch, KEY_ASSET, Launches, Manifest, Manual,
    ManualChat, ManualPanel, PackageSource, PackageState, Packages, Record, Review,
    SIGNATURE_ASSET, Setting, SettingKind, Staged, fingerprint, is_executable,
};
mod panel;
pub use panel::{
    PanelConversation, PanelEvent, PanelManifest, PanelProcess, discover_panels, loopback_url,
};
mod live_processes;

pub use attachments::LocalAttachments;
pub use catalog::AgentRouter;
pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;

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
