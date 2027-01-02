//! What the router needs from each CLI. An implementation translates the CLI's own commands,
//! protocol and events into the application's neutral operations.
use crate::SkillLocations;
use async_trait::async_trait;
use smaller_talk_application::{
    CompactionOutcome, CompactionRequest, ExecutionError, ExecutionEvent, ExecutionRequest,
    ProviderUsage, SteerCommand, TextGenerationInput,
};
use smaller_talk_domain::*;
use std::{
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};
use tokio::sync::mpsc;

/// The configured connection an operation runs with.
pub(crate) struct Launch {
    pub executable: PathBuf,
    /// Changes whenever the configuration does, so an older process is not reused.
    pub revision: u64,
    pub skill_locations: SkillLocations,
}

pub(crate) struct Turn {
    pub request: ExecutionRequest,
    pub events: mpsc::UnboundedSender<ExecutionEvent>,
    pub responses: mpsc::UnboundedReceiver<InteractionResponse>,
    pub controls: mpsc::UnboundedReceiver<SteerCommand>,
}

#[async_trait]
pub(crate) trait NativeCli: Send + Sync {
    /// Arguments of the command that reports whether the CLI is ready.
    fn readiness_args(&self) -> &'static [&'static str];
    fn readiness_from_output(&self, output: &Output) -> ProviderReadiness;
    /// How long a model list stays fresh, or `None` until a refresh or configuration change.
    fn catalog_lifetime(&self) -> Option<Duration>;
    async fn capabilities(&self, launch: Launch) -> Result<ProviderCapabilities, ExecutionError>;
    /// Keep session-scoped information that a fresh account catalog cannot supply.
    fn merge_discovered_catalog(
        &self,
        _cached: Option<&ProviderCapabilities>,
        reported: ProviderCapabilities,
    ) -> ProviderCapabilities {
        reported
    }

    /// Reconcile discovered account defaults with what an established native turn reports.
    fn merge_turn_catalog(
        &self,
        _cached: Option<&ProviderCapabilities>,
        reported: ProviderCapabilities,
    ) -> ProviderCapabilities {
        reported
    }
    /// `catalog_updated` takes a model list the CLI reports while a turn starts.
    async fn execute(
        &self,
        launch: Launch,
        turn: Turn,
        catalog_updated: &(dyn Fn(ProviderCapabilities) + Send + Sync),
    ) -> Result<(), ExecutionError>;
    async fn usage(&self, launch: Launch) -> Result<ProviderUsage, ExecutionError>;
    async fn compact(
        &self,
        launch: Launch,
        request: CompactionRequest,
    ) -> Result<CompactionOutcome, ExecutionError>;
    async fn discover_skills(
        &self,
        launch: Launch,
        workspace: &Path,
    ) -> Result<Vec<SkillDescriptor>, ExecutionError>;
    /// Whether this CLI can generate text with tools, hooks and saved sessions turned off.
    async fn text_support(
        &self,
        executable: &Path,
        managed_policy_paths: &[PathBuf],
    ) -> Result<(), ExecutionError>;
    async fn generate_text(
        &self,
        executable: &Path,
        directory: &Path,
        model: &str,
        input: TextGenerationInput,
    ) -> Result<String, ExecutionError>;
    /// Stop any processes this CLI's adapter keeps, for quitting.
    fn stop_all(&self);
}
