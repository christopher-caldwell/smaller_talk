//! Google Antigravity through its installed CLI. The CLI owns credentials and sessions.
mod compact;
use crate::{
    acp::{Acp, turn},
    live_processes::LiveProcesses,
    provider::{Launch, NativeCli, Turn},
};
use async_trait::async_trait;
use serde_json::{Value, json};
use smaller_talk_application::{
    CompactionOutcome, CompactionRequest, ExecutionError, ExecutionEvent, LinkedChatsEndpoint,
    ProviderUsage, TextGenerationInput,
};
use smaller_talk_domain::*;
use std::{
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};
use tokio::{process::Command, time::timeout};
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct GeminiCli {
    live: LiveProcesses,
}

impl GeminiCli {
    async fn connect(
        &self,
        executable: &Path,
        workspace: &Path,
        chat: Option<Uuid>,
    ) -> Result<Acp, ExecutionError> {
        let mut command = Command::new(executable);
        command.arg("acp");
        Acp::start(command, Provider::Gemini, workspace, &self.live, chat, None).await
    }

    async fn models(&self, executable: &Path) -> Result<ProviderCapabilities, ExecutionError> {
        let workspace = tempfile::tempdir()
            .map_err(|e| ExecutionError::with_source("Could not prepare model discovery", e))?;
        let mut acp = self.connect(executable, workspace.path(), None).await?;
        let params = json!({"cwd": workspace.path(), "mcpServers": []});
        let state = if acp.capabilities["sessionCapabilities"]["options"].is_object() {
            acp.call("session/options", json!({"cwd": workspace.path()}))
                .await?
        } else {
            let state = acp.call("session/new", params).await?;
            if let Some(session) = state["sessionId"].as_str() {
                close_session(&mut acp, session, true).await;
            }
            state
        };
        catalog(&state, acp.accepts_images)
    }
}

fn option<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    state["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == id)
}

fn option_values(option: Option<&Value>) -> impl Iterator<Item = &Value> {
    option
        .and_then(|value| value["options"].as_array())
        .into_iter()
        .flatten()
        .flat_map(|value| match value["options"].as_array() {
            Some(group) => group.as_slice(),
            None => std::slice::from_ref(value),
        })
}

fn selectable(value: &Value) -> bool {
    value["disabled"] != true && value["available"] != false && value["isAvailable"] != false
}

fn current<'a>(state: &'a Value, id: &str) -> Option<&'a str> {
    option(state, id)?.get("currentValue")?.as_str()
}

fn catalog(state: &Value, images: bool) -> Result<ProviderCapabilities, ExecutionError> {
    let mut models = Vec::new();
    // Reading the catalog never selects a model. An unavailable sibling cannot block discovery
    // or a later explicit choice. Ungrouped thinking levels describe the active model only.
    for model in option_values(option(state, "model")).filter(|v| selectable(v)) {
        let Some(id) = model["value"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        if models.iter().any(|entry: &ModelCapability| entry.id == id) {
            continue;
        }
        let is_default = current(state, "model") == Some(id);
        let effort_options = option(state, "thought_level").filter(|_| is_default);
        let efforts: Vec<_> = option_values(effort_options)
            .filter(|v| selectable(v))
            .filter_map(|v| v["value"].as_str().map(str::to_owned))
            .collect();
        let default_effort = effort_options
            .and_then(|o| o["currentValue"].as_str())
            .filter(|v| efforts.iter().any(|level| level == v))
            .map(str::to_owned);
        models.push(ModelCapability {
            id: id.into(),
            label: model["name"].as_str().unwrap_or(id).into(),
            efforts,
            efforts_known: is_default,
            default_effort,
            images,
            is_default,
        });
    }
    if models.is_empty() {
        return Err(ExecutionError::new(
            "Antigravity reported no available Gemini models. Check your Google account and refresh models.",
        ));
    }
    Ok(ProviderCapabilities {
        provider: Provider::Gemini,
        models,
    })
}

async fn close_session(acp: &mut Acp, session: &str, discard: bool) {
    let caps = &acp.capabilities["sessionCapabilities"];
    let method = if discard && caps["delete"].is_object() {
        "session/delete"
    } else if caps["close"].is_object() {
        "session/close"
    } else {
        return;
    };
    // Closing a metadata probe should not turn a usable catalog into an error or delay a turn.
    let _ = timeout(
        Duration::from_secs(2),
        acp.call(method, json!({"sessionId": session})),
    )
    .await;
}

async fn select(
    acp: &mut Acp,
    state: &mut Value,
    session: &str,
    id: &str,
    value: &str,
) -> Result<(), ExecutionError> {
    if !option_values(option(state, id)).any(|v| v["value"] == value && selectable(v)) {
        return Err(ExecutionError::new(format!(
            "Gemini does not offer {id} {value:?} for this session. Refresh models or choose another setting."
        )));
    }
    if current(state, id) == Some(value) {
        return Ok(());
    }
    let reply = acp
        .call_frame(
            "session/set_config_option",
            json!({"sessionId": session, "configId": id, "value": value}),
        )
        .await?;
    if reply.get("error").is_some() {
        return Err(ExecutionError::new(format!(
            "Gemini could not select {id} {value:?}: {}",
            acp.rpc_error(&reply)
        )));
    }
    let next = &reply["result"];
    if current(next, id) != Some(value) {
        return Err(ExecutionError::new(format!(
            "Gemini did not confirm {id} {value:?}."
        )));
    }
    state["configOptions"] = next["configOptions"].clone();
    Ok(())
}

async fn apply_settings(
    acp: &mut Acp,
    state: &mut Value,
    session: &str,
    settings: &ExecutionSettings,
) -> Result<(), ExecutionError> {
    if !Provider::Gemini
        .supported_permissions()
        .contains(&settings.permission_mode())
    {
        return Err(ExecutionError::new(
            "Gemini uses the Antigravity permission settings.",
        ));
    }
    // Prefer the requested model even if the provider's previous default is unavailable.
    let model = match &settings.model {
        Some(model) => model.clone(),
        None => {
            let caps = catalog(state, acp.accepts_images)?;
            caps.models
                .iter()
                .find(|m| m.is_default)
                .unwrap_or(&caps.models[0])
                .id
                .clone()
        }
    };
    select(acp, state, session, "model", &model).await?;
    if let Some(effort) = &settings.effort {
        select(acp, state, session, "thought_level", effort).await?;
    }

    let existing_mode = current(state, "mode").or_else(|| state["modes"]["currentModeId"].as_str());
    let mode = if settings.plan_mode {
        Some("plan")
    } else if existing_mode == Some("plan") {
        Some("default")
    } else {
        None
    };
    if let Some(mode) = mode {
        if option(state, "mode").is_some() {
            select(acp, state, session, "mode", mode).await?;
        } else if existing_mode != Some(mode) {
            let offered = state["modes"]["availableModes"]
                .as_array()
                .is_some_and(|modes| modes.iter().any(|item| item["id"] == mode));
            if !offered {
                return Err(ExecutionError::new(
                    "This Gemini session does not offer the requested mode.",
                ));
            }
            acp.call(
                "session/set_mode",
                json!({"sessionId": session, "modeId": mode}),
            )
            .await?;
        }
    }
    if current(state, "model") != Some(&model)
        || settings
            .effort
            .as_deref()
            .is_some_and(|value| current(state, "thought_level") != Some(value))
    {
        return Err(ExecutionError::new(
            "Gemini changed the selected model or thinking level during setup.",
        ));
    }
    Ok(())
}

async fn open_session(
    acp: &mut Acp,
    workspace: &Path,
    binding: Option<&ExecutionBinding>,
    instructions: &InstructionSnapshot,
    model: Option<&str>,
    links: Option<(&LinkedChatsEndpoint, &str)>,
) -> Result<(String, Value), ExecutionError> {
    let mut servers = Vec::new();
    if let Some((endpoint, server)) = links {
        servers.push(json!({
            "type":"http", "name": server, "url": endpoint.url,
            "headers":[{"name":"Authorization","value":format!("Bearer {}", endpoint.token)}]
        }));
    }
    let mut params = json!({"cwd": workspace, "mcpServers": servers});
    if let Some(model) = model
        && acp.capabilities["sessionCapabilities"]["options"].is_object()
    {
        params["configOptions"] = json!([{"configId": "model", "value": model}]);
    }
    if !instructions.text.is_empty() {
        if acp.capabilities["sessionCapabilities"]["systemPrompt"].is_object() {
            params["systemPrompt"] = json!({
                "mode": "append", "content": [{"type":"text", "text": instructions.text}]
            });
        } else if acp.capabilities["_meta"]["antigravity"]["systemPrompt"]["append"] == true {
            // Legacy Antigravity stores the append text in its trajectory. The app starts a
            // new native session when its instruction fingerprint changes.
            if binding.is_none() {
                params["_meta"]["antigravity"]["systemPrompt"]["append"] = json!(instructions.text);
            }
        } else {
            return Err(ExecutionError::new(
                "This Antigravity version cannot apply custom instructions.",
            ));
        }
    }
    let method = match binding {
        Some(binding) if binding.adapter_key != Provider::Gemini.key() => {
            return Err(ExecutionError::new(
                "This saved session belongs to another provider.",
            ));
        }
        Some(binding) => {
            params["sessionId"] = json!(binding.native_session_id);
            if acp.capabilities["sessionCapabilities"]["resume"].is_object() {
                "session/resume"
            } else if acp.capabilities["loadSession"] == true {
                // Setup consumes history replay so it never gets appended to the app transcript.
                "session/load"
            } else {
                return Err(ExecutionError::new(
                    "This Antigravity version cannot reopen the saved Gemini conversation.",
                ));
            }
        }
        None => "session/new",
    };
    let state = acp.call(method, params).await?;
    let session = binding
        .map(|b| b.native_session_id.as_str())
        .or_else(|| state["sessionId"].as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ExecutionError::new("Antigravity did not return a Gemini session ID."))?;
    Ok((session.into(), state))
}

fn gemini_usage(report: &Value) -> Result<ProviderUsage, ExecutionError> {
    let command = &report["command"];
    if report["status"] != "SUCCESS" || report["num_turns"] != 0 || command["name"] != "usage" {
        return Err(ExecutionError::new(
            "Antigravity did not return a quota report. Check your Antigravity sign-in.",
        ));
    }
    let groups = command["data"]["groups"]
        .as_array()
        .ok_or_else(|| ExecutionError::new("Antigravity returned an unreadable quota report."))?;
    let mut lines = Vec::new();
    for group in groups {
        let label = group["name"].as_str().unwrap_or("Gemini");
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let Some(fraction) = bucket["remaining_fraction"]
                .as_f64()
                .filter(|fraction| (0.0..=1.0).contains(fraction))
            else {
                continue;
            };
            let name = bucket["name"].as_str().unwrap_or("Quota");
            let window = bucket["window"].as_str().unwrap_or_default();
            let window = if window.is_empty() {
                String::new()
            } else {
                format!(" ({window})")
            };
            lines.push(format!(
                "{label} · {name}{window} · {:.0}% left",
                fraction * 100.0
            ));
        }
    }
    if lines.is_empty() {
        lines.push("Antigravity reported no quota balances for this account.".into());
    }
    Ok(ProviderUsage::Report(lines.join("\n")))
}

#[async_trait]
impl NativeCli for GeminiCli {
    fn readiness_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn readiness_from_output(&self, output: &Output) -> ProviderReadiness {
        if output.status.success() && !output.stdout.is_empty() {
            ProviderReadiness::Ready
        } else {
            ProviderReadiness::Unavailable("Could not check the Antigravity CLI version.".into())
        }
    }

    fn catalog_lifetime(&self) -> Option<Duration> {
        Some(Duration::from_secs(300))
    }

    async fn capabilities(&self, launch: Launch) -> Result<ProviderCapabilities, ExecutionError> {
        self.models(&launch.executable).await
    }

    fn merge_discovered_catalog(
        &self,
        cached: Option<&ProviderCapabilities>,
        mut reported: ProviderCapabilities,
    ) -> ProviderCapabilities {
        if let Some(cached) = cached {
            for model in reported
                .models
                .iter_mut()
                .filter(|model| !model.efforts_known)
            {
                if let Some(previous) = cached.models.iter().find(|entry| entry.id == model.id) {
                    // Keep suggestions visible, but let the native session validate them.
                    model.efforts.clone_from(&previous.efforts);
                }
            }
        }
        reported
    }

    fn merge_turn_catalog(
        &self,
        cached: Option<&ProviderCapabilities>,
        mut reported: ProviderCapabilities,
    ) -> ProviderCapabilities {
        // A turn reports the levels for its selected model. Only account discovery
        // establishes defaults, because a new or resumed session can have its own overrides.
        for model in &mut reported.models {
            let previous =
                cached.and_then(|catalog| catalog.models.iter().find(|entry| entry.id == model.id));
            if !model.efforts_known
                && let Some(previous) = previous
            {
                model.efforts.clone_from(&previous.efforts);
                model.efforts_known = previous.efforts_known;
            }
            model.default_effort = previous
                .and_then(|entry| entry.default_effort.as_ref())
                .filter(|effort| model.allows_effort(effort))
                .cloned();
            model.is_default = previous.is_some_and(|entry| entry.is_default);
        }
        reported
    }

    async fn usage(&self, launch: Launch) -> Result<ProviderUsage, ExecutionError> {
        let report = crate::usage::read_cli_report(
            &launch.executable,
            &["usage", "--json"],
            "Antigravity usage",
        )
        .await?;
        gemini_usage(&report)
    }

    async fn execute(
        &self,
        launch: Launch,
        turn: Turn,
        catalog_updated: &(dyn Fn(ProviderCapabilities) + Send + Sync),
    ) -> Result<(), ExecutionError> {
        let Turn {
            request,
            events,
            responses,
            controls: _controls,
        } = turn;
        if request.continuation {
            return Err(ExecutionError::new(
                "Antigravity has no background follow-up to display.",
            ));
        }
        let skill = if request.skills.is_empty() {
            None
        } else {
            let skills = self
                .discover_skills(
                    Launch {
                        executable: launch.executable.clone(),
                        revision: launch.revision,
                        skill_locations: launch.skill_locations,
                    },
                    &request.workspace,
                )
                .await?;
            crate::skills::validate_selected(
                &skills,
                Provider::Gemini,
                &request.workspace,
                &request.prompt,
                &request.skills,
            )?;
            skills
                .into_iter()
                .find(|skill| skill.reference == request.skills[0].reference)
        };
        let prompt = turn::prompt(&request).await?;
        let mut acp = self
            .connect(
                &launch.executable,
                &request.workspace,
                Some(request.chat_id),
            )
            .await?;
        if !acp.accepts_images && request.attachments.iter().any(Attachment::is_image) {
            return Err(ExecutionError::new(
                "This Antigravity session does not accept images.",
            ));
        }
        let mut app_tool_server = None;
        if request.linked_chats.is_some() {
            if acp.capabilities["mcpCapabilities"]["http"] == true {
                // A chat-scoped server name stays stable across resume and stays distinct
                // from similarly named servers in the user's standalone CLI configuration.
                app_tool_server = Some(format!("st_{}", request.chat_id.simple()));
            } else {
                let _ = events.send(ExecutionEvent::Notice(
                    "This Antigravity version cannot connect Smaller Talk’s linked chat and schedule tools.".into(),
                ));
            }
        }
        let (session, mut state) = open_session(
            &mut acp,
            &request.workspace,
            request.binding.as_ref(),
            &request.instructions,
            request.settings.model.as_deref(),
            request
                .linked_chats
                .as_ref()
                .zip(app_tool_server.as_deref()),
        )
        .await?;
        acp.app_tool_server = app_tool_server;
        let ready = async {
            apply_settings(&mut acp, &mut state, &session, &request.settings).await?;
            if let Some(skill) = &skill {
                turn::require_skill(&mut acp, skill).await?;
            }
            Ok::<(), ExecutionError>(())
        }
        .await;
        if let Err(error) = ready {
            close_session(&mut acp, &session, request.binding.is_none()).await;
            return Err(error);
        }
        if let Ok(caps) = catalog(&state, acp.accepts_images) {
            catalog_updated(caps);
        }
        events
            .send(ExecutionEvent::BindingEstablished(ExecutionBinding {
                adapter_key: Provider::Gemini.key().into(),
                native_session_id: session.clone(),
                instructions_fingerprint: request.instructions.fingerprint.clone(),
            }))
            .map_err(|_| ExecutionError::new("The chat closed before Gemini could continue."))?;
        let outcome = turn::run(&mut acp, &session, prompt, &request, &events, responses).await;
        if outcome.is_ok() {
            close_session(&mut acp, &session, false).await;
        }
        outcome
    }

    async fn compact(
        &self,
        launch: Launch,
        request: CompactionRequest,
    ) -> Result<CompactionOutcome, ExecutionError> {
        let mut acp = self
            .connect(
                &launch.executable,
                &request.workspace,
                Some(request.chat_id),
            )
            .await?;
        let (session, mut state) = open_session(
            &mut acp,
            &request.workspace,
            Some(&request.binding),
            &request.instructions,
            request.settings.model.as_deref(),
            None,
        )
        .await?;
        apply_settings(&mut acp, &mut state, &session, &request.settings).await?;
        let model = current(&state, "model").ok_or_else(|| {
            ExecutionError::new("Antigravity did not confirm the model for compaction.")
        })?;
        let effort = current(&state, "thought_level");
        if acp.capabilities["sessionCapabilities"]["close"].is_object() {
            acp.call("session/close", json!({"sessionId": session}))
                .await?;
        }
        acp.shutdown().await?;
        compact::run(
            &launch.executable,
            &request.workspace,
            request.chat_id,
            &session,
            model,
            effort,
            &self.live,
        )
        .await
    }

    async fn discover_skills(
        &self,
        launch: Launch,
        workspace: &Path,
    ) -> Result<Vec<SkillDescriptor>, ExecutionError> {
        let workspace = workspace.to_owned();
        tokio::task::spawn_blocking(move || {
            crate::skills::gemini_skills(&launch.skill_locations, &workspace)
        })
        .await
        .map_err(|e| ExecutionError::with_source("Skill discovery stopped", e))?
    }

    async fn text_support(
        &self,
        _executable: &Path,
        _managed: &[PathBuf],
    ) -> Result<(), ExecutionError> {
        Err(ExecutionError::new(
            "Response shortening is unavailable with Gemini.",
        ))
    }

    async fn generate_text(
        &self,
        executable: &Path,
        _directory: &Path,
        _model: &str,
        _input: TextGenerationInput,
    ) -> Result<String, ExecutionError> {
        self.text_support(executable, &[])
            .await
            .map(|()| String::new())
    }

    fn stop_all(&self) {
        self.live.ask_all_to_stop();
    }
}
