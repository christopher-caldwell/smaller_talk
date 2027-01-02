use super::{CodexAdapter, CodexSessions};
use crate::provider::{Launch, NativeCli, Turn};
use async_trait::async_trait;
use smaller_talk_application::{
    CompactionOutcome, CompactionRequest, ExecutionAdapter, ExecutionError, ProviderUsage,
    TextGenerationInput,
};
use smaller_talk_domain::*;
use std::{
    path::{Path, PathBuf},
    process::Output,
    sync::Arc,
    time::Duration,
};

#[derive(Default)]
pub(crate) struct CodexCli {
    pub sessions: Arc<CodexSessions>,
}

impl CodexCli {
    fn adapter(&self, launch: Launch) -> CodexAdapter {
        CodexAdapter::new(launch.executable).with_sessions(self.sessions.clone())
    }
}

/// Where Codex is installed when neither `PATH` nor `~/.local/bin` has it.
pub(crate) fn installed_executable(home: &Path) -> Option<PathBuf> {
    ["/opt/homebrew/bin/codex", "/usr/local/bin/codex"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| crate::is_executable(path))
        .or_else(|| {
            std::fs::read_dir(home.join(".nvm/versions/node"))
                .ok()?
                .filter_map(Result::ok)
                .map(|entry| entry.path().join("bin/codex"))
                .filter(|path| crate::is_executable(path))
                .max()
        })
}

#[async_trait]
impl NativeCli for CodexCli {
    fn readiness_args(&self) -> &'static [&'static str] {
        &["login", "status"]
    }
    fn readiness_from_output(&self, output: &Output) -> ProviderReadiness {
        if output.status.success() {
            ProviderReadiness::Ready
        } else {
            ProviderReadiness::SignedOut
        }
    }
    fn catalog_lifetime(&self) -> Option<Duration> {
        Some(Duration::from_secs(300))
    }
    async fn capabilities(&self, launch: Launch) -> Result<ProviderCapabilities, ExecutionError> {
        CodexAdapter::new(launch.executable)
            .capabilities(Provider::Codex)
            .await
    }
    async fn execute(
        &self,
        launch: Launch,
        turn: Turn,
        _catalog_updated: &(dyn Fn(ProviderCapabilities) + Send + Sync),
    ) -> Result<(), ExecutionError> {
        self.adapter(launch)
            .execute_controlled(turn.request, turn.events, turn.responses, turn.controls)
            .await
    }
    async fn usage(&self, launch: Launch) -> Result<ProviderUsage, ExecutionError> {
        self.adapter(launch).account_usage().await
    }

    async fn compact(
        &self,
        launch: Launch,
        request: CompactionRequest,
    ) -> Result<CompactionOutcome, ExecutionError> {
        self.adapter(launch).compact(request).await
    }
    async fn discover_skills(
        &self,
        launch: Launch,
        workspace: &Path,
    ) -> Result<Vec<SkillDescriptor>, ExecutionError> {
        CodexAdapter::new(launch.executable)
            .discover_skills(workspace)
            .await
    }
    async fn text_support(
        &self,
        executable: &Path,
        _managed_policy_paths: &[PathBuf],
    ) -> Result<(), ExecutionError> {
        crate::rewriting::codex::support(executable).await
    }
    async fn generate_text(
        &self,
        executable: &Path,
        directory: &Path,
        _model: &str,
        input: TextGenerationInput,
    ) -> Result<String, ExecutionError> {
        crate::rewriting::codex::generate(executable, directory, &input).await
    }
    fn stop_all(&self) {
        self.sessions.stop_all();
    }
}
