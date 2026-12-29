use crate::AgentRouter;
use async_trait::async_trait;
use smaller_talk_application::{ExecutionError, TextGenerationInput, TextGenerator};
use smaller_talk_domain::Provider;
use std::{path::PathBuf, sync::Arc};

pub(crate) mod claude;
pub(crate) mod codex;

/// Standalone text work never shares an execution session or its project directory.
pub struct CliTextGenerator {
    router: Arc<AgentRouter>,
    scratch: PathBuf,
    managed_policy_paths: Vec<PathBuf>,
}
impl CliTextGenerator {
    pub fn new(
        router: Arc<AgentRouter>,
        scratch: PathBuf,
        managed_policy_paths: Vec<PathBuf>,
    ) -> Self {
        Self {
            router,
            scratch,
            managed_policy_paths,
        }
    }
}
#[async_trait]
impl TextGenerator for CliTextGenerator {
    async fn support(&self, provider: Provider) -> Result<(), ExecutionError> {
        let executable = self.router.executable_for(provider)?;
        self.router
            .cli(provider)
            .text_support(&executable, &self.managed_policy_paths)
            .await
    }
    async fn generate(&self, input: TextGenerationInput) -> Result<String, ExecutionError> {
        let provider = input.settings.provider;
        self.support(provider).await?;
        let executable = self.router.executable_for(provider)?;
        tokio::fs::create_dir_all(&self.scratch)
            .await
            .map_err(|e| {
                ExecutionError::with_source("Could not prepare isolated rewrite storage", e)
            })?;
        let directory = tempfile::Builder::new()
            .prefix("answer-")
            .tempdir_in(&self.scratch)
            .map_err(|e| {
                ExecutionError::with_source("Could not create isolated rewrite directory", e)
            })?;
        let model = input
            .settings
            .model
            .clone()
            .ok_or_else(|| ExecutionError::new("Choose a rewrite model in Settings"))?;
        self.router
            .cli(provider)
            .generate_text(&executable, directory.path(), &model, input)
            .await
    }
}
