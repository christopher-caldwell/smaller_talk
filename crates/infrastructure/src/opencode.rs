//! OpenCode through its Agent Client Protocol server. The CLI keeps its own accounts,
//! settings, instruction files and models; a process here lasts for one operation.
mod config;
mod skills;
pub(crate) use skills::config_dir;

use crate::{
    acp::{Acp, turn},
    live_processes::LiveProcesses,
    provider::{Launch, NativeCli, Turn},
};
use async_trait::async_trait;
use serde_json::{Value, json};
use smaller_talk_application::{
    CompactionOutcome, CompactionRequest, DiagnosticEvent, ExecutionError, ExecutionEvent,
    ProviderUsage, TextGenerationInput,
};
use smaller_talk_domain::*;
use std::{
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};
use tokio::process::Command;

#[derive(Default)]
pub(crate) struct OpenCodeCli {
    live: LiveProcesses,
}

/// Where OpenCode is installed when neither `PATH` nor `~/.local/bin` has it.
pub(crate) fn installed_executable(home: &Path) -> Option<PathBuf> {
    [
        PathBuf::from("/opt/homebrew/bin/opencode"),
        PathBuf::from("/usr/local/bin/opencode"),
        home.join(".opencode/bin/opencode"),
    ]
    .into_iter()
    .find(|path| crate::is_executable(path))
}

/// Holds the app's custom instructions while the process that reads them runs.
struct Instructions(tempfile::TempDir);

impl Instructions {
    fn write(snapshot: &InstructionSnapshot) -> Result<Option<Self>, ExecutionError> {
        if snapshot.text.is_empty() {
            return Ok(None);
        }
        let failed = |e| ExecutionError::with_source("Could not prepare custom instructions", e);
        let folder = tempfile::tempdir().map_err(failed)?;
        std::fs::write(folder.path().join("instructions.md"), &snapshot.text).map_err(failed)?;
        Ok(Some(Self(folder)))
    }
    fn path(&self) -> PathBuf {
        self.0.path().join("instructions.md")
    }
}

/// The option with this id in a session's `configOptions`.
fn option<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    state["configOptions"]
        .as_array()?
        .iter()
        .find(|o| o["id"] == id)
}

fn values(option: &Value) -> impl Iterator<Item = (&str, &str)> {
    option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let value = o["value"].as_str()?;
            Some((value, o["name"].as_str().unwrap_or(value)))
        })
}

enum SelectionFailure {
    Option(ExecutionError),
    Mismatch(ExecutionError),
    Session(ExecutionError),
}

impl From<SelectionFailure> for ExecutionError {
    fn from(failure: SelectionFailure) -> Self {
        match failure {
            SelectionFailure::Option(error)
            | SelectionFailure::Mismatch(error)
            | SelectionFailure::Session(error) => error,
        }
    }
}

/// Set an option to exactly the chosen value, and confirm that the CLI took it.
async fn select(
    acp: &mut Acp,
    session: &str,
    state: &mut Value,
    id: &str,
    value: &str,
    phase: &'static str,
) -> Result<(), SelectionFailure> {
    let what = if id == "mode" { "agent" } else { id };
    let failed = |reason: &'static str| {
        DiagnosticEvent::new("opencode", "selection_failed")
            .fact("phase", phase)
            .fact("option", id)
            .fact("requested", value)
            .fact("reason", reason)
            .record();
    };
    if !option(state, id).is_some_and(|o| values(o).any(|(v, _)| v == value)) {
        failed("not_listed");
        return Err(SelectionFailure::Option(ExecutionError::new(format!(
            "OpenCode does not offer {what} {value:?}. Choose another in the model picker or refresh models."
        ))));
    }
    let mut frame = acp
        .call_frame(
            "session/set_config_option",
            json!({"sessionId": session, "configId": id, "value": value}),
        )
        .await
        .map_err(|error| {
            failed("session_failed");
            SelectionFailure::Session(error)
        })?;
    if frame.get("error").is_some() {
        failed("request_rejected");
        return Err(SelectionFailure::Option(ExecutionError::new(format!(
            "OpenCode rejected {what} {value:?}: {}",
            acp.rpc_error(&frame)
        ))));
    }
    let next = frame["result"].take();
    if option(&next, id).is_none_or(|o| o["currentValue"] != value) {
        failed("selection_mismatch");
        return Err(SelectionFailure::Mismatch(ExecutionError::new(format!(
            "OpenCode did not confirm {what} {value:?}. Refresh models and try again."
        ))));
    }
    *state = next;
    Ok(())
}

async fn apply_settings(
    acp: &mut Acp,
    session: &str,
    mut state: Value,
    settings: &ExecutionSettings,
) -> Result<(), ExecutionError> {
    // Selecting an agent can change the model, so do it before applying the user's choice.
    let supervised = settings.permission_mode() == PermissionMode::Supervised;
    if supervised {
        select(acp, session, &mut state, "mode", config::AGENT, "execution").await?;
    }
    let model = settings
        .model
        .as_deref()
        .ok_or_else(|| ExecutionError::new("Select an OpenCode model before continuing."))?;
    select(acp, session, &mut state, "model", model, "execution").await?;
    // A resumed session keeps its last effort, so "no choice" is set explicitly.
    match &settings.effort {
        Some(effort) => select(acp, session, &mut state, "effort", effort, "execution").await?,
        None if option(&state, "effort").is_some() => {
            select(acp, session, &mut state, "effort", "default", "execution").await?;
        }
        None => {}
    }
    if option(&state, "model").is_none_or(|o| o["currentValue"] != model)
        || (supervised && option(&state, "mode").is_none_or(|o| o["currentValue"] != config::AGENT))
    {
        DiagnosticEvent::new("opencode", "selection_failed")
            .fact("phase", "execution")
            .fact("requested", model)
            .fact("reason", "model_or_agent_changed")
            .record();
        return Err(ExecutionError::new(format!(
            "OpenCode changed the selected model {model:?} or agent. Refresh models and try again."
        )));
    }
    Ok(())
}

impl OpenCodeCli {
    /// Start a process with this operation's settings.
    async fn open(
        &self,
        executable: &Path,
        workspace: &Path,
        chat: uuid::Uuid,
        settings: &ExecutionSettings,
        instructions: Option<&Instructions>,
        linked: Option<&smaller_talk_application::LinkedChatsEndpoint>,
    ) -> Result<Acp, ExecutionError> {
        if settings.plan_mode {
            return Err(ExecutionError::new(
                "Plan mode is not available with OpenCode. Switch to Chat.",
            ));
        }
        let mode = settings.permission_mode();
        if !Provider::OpenCode.supported_permissions().contains(&mode) {
            return Err(ExecutionError::new(
                "The selected permissions are unavailable with OpenCode.",
            ));
        }
        let supervised = mode == PermissionMode::Supervised;
        let app_tool_server = linked.map(|_| crate::linked_chats::server_name(workspace));
        let content = config::content(
            supervised,
            linked
                .zip(app_tool_server.as_ref())
                .map(|(endpoint, name)| (name.clone(), endpoint.url.as_str())),
            instructions.map(Instructions::path).as_deref(),
        );
        // Leave inherited configuration, which can contain credentials, entirely to the CLI.
        let mut command = Command::new(executable);
        let mut check = Command::new(executable);
        let config_file = config::apply(&mut command, &mut check, content)?;
        if let Some(endpoint) = linked {
            let header = format!("Bearer {}", endpoint.token);
            command.env(crate::linked_chats::TOKEN_VARIABLE, &header);
            check.env(crate::linked_chats::TOKEN_VARIABLE, &header);
        }
        if supervised {
            config::verify_supervised(check, workspace).await?;
        }
        command.arg("acp");
        let mut acp = Acp::start(
            command,
            Provider::OpenCode,
            workspace,
            &self.live,
            Some(chat),
            config_file,
        )
        .await?;
        acp.app_tool_server = app_tool_server;
        Ok(acp)
    }

    async fn run(&self, turn: Turn, launch: Launch) -> Result<(), ExecutionError> {
        let Turn {
            request,
            events,
            responses,
            controls: _controls,
        } = turn;
        if request.continuation {
            return Err(ExecutionError::new("OpenCode has no follow-up to show"));
        }
        // Checked before a session exists, so a refused message leaves nothing behind.
        let selected = if request.skills.is_empty() {
            None
        } else {
            let entries = skills::discover(&launch.skill_locations, &request.workspace)?;
            crate::skills::validate_selected(
                &entries,
                Provider::OpenCode,
                &request.workspace,
                &request.prompt,
                &request.skills,
            )?;
            entries
                .into_iter()
                .find(|d| d.reference == request.skills[0].reference)
        };
        let prompt = turn::prompt(&request).await?;
        let instructions = Instructions::write(&request.instructions)?;
        let mut acp = self
            .open(
                &launch.executable,
                &request.workspace,
                request.chat_id,
                &request.settings,
                instructions.as_ref(),
                request.linked_chats.as_ref(),
            )
            .await?;
        let mut params = json!({"cwd": request.workspace, "mcpServers": []});
        let method = match &request.binding {
            Some(binding) => {
                params["sessionId"] = json!(binding.native_session_id);
                "session/resume"
            }
            None => "session/new",
        };
        let state = acp.call(method, params).await?;
        let session = match &request.binding {
            Some(binding) => binding.native_session_id.clone(),
            None => state["sessionId"]
                .as_str()
                .ok_or_else(|| ExecutionError::new("OpenCode did not return a session"))?
                .to_owned(),
        };
        let ready = async {
            apply_settings(&mut acp, &session, state, &request.settings).await?;
            if let Some(skill) = &selected {
                turn::require_skill(&mut acp, skill).await?;
            }
            Ok::<_, ExecutionError>(())
        }
        .await;
        if let Err(error) = ready {
            if request.binding.is_none() {
                let _ = acp
                    .call("session/delete", json!({"sessionId": session}))
                    .await;
            }
            return Err(error);
        }
        events
            .send(ExecutionEvent::BindingEstablished(ExecutionBinding {
                instructions_fingerprint: None,
                adapter_key: Provider::OpenCode.key().into(),
                native_session_id: session.clone(),
            }))
            .map_err(|_| ExecutionError::new("The chat closed before OpenCode could continue"))?;
        turn::run(&mut acp, &session, prompt, &request, &events, responses).await
    }

    async fn compact_session(
        &self,
        executable: &Path,
        request: CompactionRequest,
    ) -> Result<CompactionOutcome, ExecutionError> {
        let instructions = Instructions::write(&request.instructions)?;
        let mut acp = self
            .open(
                executable,
                &request.workspace,
                request.chat_id,
                &request.settings,
                instructions.as_ref(),
                None,
            )
            .await?;
        let session = request.binding.native_session_id.as_str();
        let state = acp
            .call(
                "session/resume",
                json!({"sessionId": session, "cwd": request.workspace, "mcpServers": []}),
            )
            .await?;
        apply_settings(&mut acp, session, state, &request.settings).await?;
        turn::compact(&mut acp, session).await
    }

    /// The models of the global configuration, from a session that is deleted afterwards.
    async fn models(&self, executable: &Path) -> Result<ProviderCapabilities, ExecutionError> {
        let folder = tempfile::tempdir()
            .map_err(|e| ExecutionError::with_source("Could not prepare model discovery", e))?;
        let mut acp = Acp::start(
            {
                let mut command = Command::new(executable);
                command.arg("acp");
                command
            },
            Provider::OpenCode,
            folder.path(),
            &self.live,
            None,
            None,
        )
        .await?;
        let mut state = acp
            .call(
                "session/new",
                json!({"cwd": folder.path(), "mcpServers": []}),
            )
            .await?;
        let session = state["sessionId"]
            .as_str()
            .ok_or_else(|| ExecutionError::new("OpenCode did not return a session"))?
            .to_owned();
        let models = async {
            let Some(listed) = option(&state, "model") else {
                return Ok(Vec::new());
            };
            let default = listed["currentValue"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let listed: Vec<_> = values(listed)
                .map(|(id, name)| (id.to_owned(), name.to_owned()))
                .collect();
            let mut models = Vec::new();
            for (id, label) in listed {
                // Effort levels are reported only for the session's current model.
                // OpenCode can briefly report the previous model. Retry only this probe,
                // never a prompt, explicit rejection or failed transport.
                let mut selection =
                    select(&mut acp, &session, &mut state, "model", &id, "discovery").await;
                if matches!(selection, Err(SelectionFailure::Mismatch(_))) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    selection =
                        select(&mut acp, &session, &mut state, "model", &id, "discovery").await;
                }
                match selection {
                    Ok(()) => {}
                    Err(SelectionFailure::Option(_) | SelectionFailure::Mismatch(_)) => continue,
                    Err(SelectionFailure::Session(error)) => return Err(error),
                }
                let efforts = option(&state, "effort")
                    .map(|o| {
                        values(o)
                            .filter(|(v, _)| *v != "default")
                            .map(|(v, _)| v.to_owned())
                            .collect()
                    })
                    .unwrap_or_default();
                models.push(ModelCapability {
                    is_default: id == default,
                    id,
                    label,
                    efforts,
                    efforts_known: true,
                    default_effort: None,
                    // ACP advertises image input at agent level. The CLI checks the model.
                    images: acp.accepts_images,
                });
            }
            Ok::<_, ExecutionError>(models)
        }
        .await;
        let _ = acp
            .call("session/delete", json!({"sessionId": session}))
            .await;
        let models = models?;
        if models.is_empty() {
            return Err(ExecutionError::new(
                "OpenCode model discovery found no usable models. Check the OpenCode CLI, then refresh.",
            ));
        }
        Ok(ProviderCapabilities {
            provider: Provider::OpenCode,
            models,
        })
    }
}

fn opencode_usage(report: &Value) -> Result<ProviderUsage, ExecutionError> {
    let (Some(sessions), Some(input), Some(output), Some(cost)) = (
        report["sessions"].as_u64(),
        report["tokens"]["input"].as_u64(),
        report["tokens"]["output"].as_u64(),
        report["cost"].as_f64(),
    ) else {
        return Err(ExecutionError::new(
            "OpenCode returned an unreadable stats report.",
        ));
    };
    Ok(ProviderUsage::Report(format!(
        "OpenCode local stats, last 7 days\n{sessions} sessions · {input} input tokens · {output} output tokens · ${cost:.2} recorded cost"
    )))
}

#[async_trait]
impl NativeCli for OpenCodeCli {
    fn readiness_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    /// Ready means a usable CLI. Accounts are the CLI's own, and its errors name them.
    fn readiness_from_output(&self, output: &Output) -> ProviderReadiness {
        let version = String::from_utf8_lossy(&output.stdout);
        let major = version
            .split_whitespace()
            .last()
            .and_then(|v| v.trim_start_matches('v').split('.').next())
            .and_then(|v| v.parse::<u32>().ok());
        if output.status.success() && major.is_some_and(|major| major >= 2) {
            ProviderReadiness::Ready
        } else {
            ProviderReadiness::Unavailable("Smaller Talk needs OpenCode 2 or later.".into())
        }
    }
    fn catalog_lifetime(&self) -> Option<Duration> {
        Some(Duration::from_secs(300))
    }
    async fn capabilities(&self, launch: Launch) -> Result<ProviderCapabilities, ExecutionError> {
        self.models(&launch.executable).await
    }
    async fn usage(&self, launch: Launch) -> Result<ProviderUsage, ExecutionError> {
        let report = crate::usage::read_cli_report(
            &launch.executable,
            &["stats", "--days", "7", "--json"],
            "OpenCode stats",
        )
        .await?;
        opencode_usage(&report)
    }

    async fn execute(
        &self,
        launch: Launch,
        turn: Turn,
        _catalog_updated: &(dyn Fn(ProviderCapabilities) + Send + Sync),
    ) -> Result<(), ExecutionError> {
        self.run(turn, launch).await
    }
    async fn compact(
        &self,
        launch: Launch,
        request: CompactionRequest,
    ) -> Result<CompactionOutcome, ExecutionError> {
        self.compact_session(&launch.executable, request).await
    }
    async fn discover_skills(
        &self,
        launch: Launch,
        workspace: &Path,
    ) -> Result<Vec<SkillDescriptor>, ExecutionError> {
        let workspace = workspace.to_owned();
        tokio::task::spawn_blocking(move || skills::discover(&launch.skill_locations, &workspace))
            .await
            .map_err(|e| ExecutionError::with_source("Skill discovery stopped", e))?
    }
    async fn text_support(
        &self,
        _executable: &Path,
        _managed_policy_paths: &[PathBuf],
    ) -> Result<(), ExecutionError> {
        Err(ExecutionError::new(
            "Shortening is not available with OpenCode.",
        ))
    }
    async fn generate_text(
        &self,
        _executable: &Path,
        _directory: &Path,
        _model: &str,
        _input: TextGenerationInput,
    ) -> Result<String, ExecutionError> {
        Err(ExecutionError::new(
            "Shortening is not available with OpenCode.",
        ))
    }
    fn stop_all(&self) {
        self.live.ask_all_to_stop();
    }
}
