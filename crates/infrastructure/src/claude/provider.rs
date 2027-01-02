use super::{ClaudeAdapter, ClaudeSessions};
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
pub(crate) struct ClaudeCli {
    pub sessions: Arc<ClaudeSessions>,
}

impl ClaudeCli {
    fn adapter(&self, launch: Launch) -> ClaudeAdapter {
        ClaudeAdapter::new(launch.executable)
            .with_skill_locations(launch.skill_locations)
            .with_sessions(self.sessions.clone(), launch.revision)
    }
}

#[async_trait]
impl NativeCli for ClaudeCli {
    fn readiness_args(&self) -> &'static [&'static str] {
        &["auth", "status", "--json"]
    }
    fn readiness_from_output(&self, output: &Output) -> ProviderReadiness {
        match serde_json::from_slice::<serde_json::Value>(&output.stdout)
            .ok()
            .and_then(|v| v["loggedIn"].as_bool())
        {
            Some(true) => ProviderReadiness::Ready,
            Some(false) => ProviderReadiness::SignedOut,
            None => ProviderReadiness::Unavailable(
                "The CLI did not return a readable sign-in status. Check its installation.".into(),
            ),
        }
    }
    fn catalog_lifetime(&self) -> Option<Duration> {
        None
    }
    async fn capabilities(&self, launch: Launch) -> Result<ProviderCapabilities, ExecutionError> {
        // Listing models starts a process of its own, outside the parked sessions.
        ClaudeAdapter::new(launch.executable)
            .capabilities(Provider::Claude)
            .await
    }
    async fn execute(
        &self,
        launch: Launch,
        turn: Turn,
        catalog_updated: &(dyn Fn(ProviderCapabilities) + Send + Sync),
    ) -> Result<(), ExecutionError> {
        self.adapter(launch)
            .run(
                turn.request,
                turn.events,
                turn.responses,
                turn.controls,
                catalog_updated,
            )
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
        let workspace = workspace.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::skills::claude_skills(&launch.skill_locations, &workspace)
        })
        .await
        .map_err(|e| ExecutionError::with_source("Skill discovery stopped", e))?
    }
    async fn text_support(
        &self,
        executable: &Path,
        managed_policy_paths: &[PathBuf],
    ) -> Result<(), ExecutionError> {
        crate::rewriting::claude::support(executable, managed_policy_paths).await
    }
    async fn generate_text(
        &self,
        executable: &Path,
        directory: &Path,
        model: &str,
        input: TextGenerationInput,
    ) -> Result<String, ExecutionError> {
        crate::rewriting::claude::generate(executable, directory, model, input).await
    }
    fn stop_all(&self) {
        self.sessions.stop_all();
    }
}
