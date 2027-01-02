use std::{
    collections::{BTreeSet, HashSet, VecDeque},
    ffi::OsString,
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use smaller_talk_application::{
    DiagnosticEvent, ExecutionAdapter, ExecutionError, ExecutionEvent, ExecutionRequest,
    SteerCommand, SteerOutcome,
};
use smaller_talk_domain::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::mpsc,
    time::{Instant, sleep_until, timeout},
};

mod delegation;
mod inputs;
mod plan;
mod provider;
mod session;
mod usage;
pub(crate) use provider::ClaudeCli;
pub(crate) use session::ClaudeSessions;
use session::{ClaudeProcess, ProcessWatch, Startup};

// Long silent tool calls are allowed, but a disconnected backend must leave the queue recoverable.
const TURN_INACTIVITY_LIMIT: Duration = Duration::from_secs(10 * 60);
// Claude starts a follow-up turn right after the `result` that precedes it. A run's end that
// Claude took into the turn instead starts none, so the wait for it is bounded.
const FOLLOW_UP_GRACE: Duration = Duration::from_secs(5);
/// Claude Code's documented switch: `0` makes it wait for MCP servers before the first query.
const WAIT_FOR_MCP_VARIABLE: &str = "MCP_CONNECTION_NONBLOCKING";

#[derive(Clone)]
pub struct ClaudeAdapter {
    executable: PathBuf,
    skill_locations: crate::SkillLocations,
    sessions: Arc<ClaudeSessions>,
    revision: u64,
}
impl ClaudeAdapter {
    pub(crate) fn executable(&self) -> &std::path::Path {
        &self.executable
    }
    pub fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            skill_locations: crate::SkillLocations::default(),
            sessions: Arc::new(ClaudeSessions::default()),
            revision: 0,
        }
    }

    pub(crate) fn with_skill_locations(mut self, locations: crate::SkillLocations) -> Self {
        self.skill_locations = locations;
        self
    }
    pub(crate) fn with_sessions(mut self, sessions: Arc<ClaudeSessions>, revision: u64) -> Self {
        self.sessions = sessions;
        self.revision = revision;
        self
    }

    fn startup(&self, request: &ExecutionRequest) -> Startup {
        let mut arguments = Vec::<OsString>::new();
        if !request.instructions.text.is_empty() {
            arguments.extend([
                "--append-system-prompt".into(),
                (&request.instructions.text).into(),
            ]);
        }
        if let Some(mode) = claude_permission_mode(&request.settings) {
            arguments.extend(["--permission-mode".into(), mode.into()]);
        }
        if let Some(model) = &request.settings.model {
            arguments.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = &request.settings.effort {
            arguments.extend(["--effort".into(), effort.into()]);
        }
        let directories: BTreeSet<_> = request
            .attachments
            .iter()
            .filter_map(|file| file.path.parent())
            .collect();
        for directory in directories {
            arguments.extend(["--add-dir".into(), directory.into()]);
        }
        if let Some(endpoint) = &request.linked_chats {
            let name = crate::linked_chats::server_name(&request.workspace);
            // Claude expands the variable, so the token stays out of the argument list.
            let config = json!({ "mcpServers": { name: {
                "type": "http",
                "url": endpoint.url,
                "headers": {
                    "Authorization": format!("Bearer ${{{}}}", crate::linked_chats::TOKEN_VARIABLE)
                },
                // In milliseconds. A schedule tool waits for the user's approval.
                "timeout": (smaller_talk_application::APP_APPROVAL_WAIT.as_secs() + 60) * 1000
            }}});
            arguments.extend(["--mcp-config".into(), config.to_string().into()]);
        }
        Startup {
            arguments,
            linked_chats_token: request.linked_chats.as_ref().map(|e| e.token.clone()),
            workspace: request.workspace.clone(),
            executable: self.executable.clone(),
            revision: self.revision,
        }
    }

    async fn content(
        &self,
        prompt: &str,
        prior: Option<&str>,
        attachments: &[Attachment],
        skills: &[SkillMention],
        workspace: &std::path::Path,
        commands: &[String],
    ) -> Result<Vec<Value>, ExecutionError> {
        if !skills.is_empty() {
            let entries = crate::skills::claude_skills(&self.skill_locations, workspace)?;
            crate::skills::validate_selected(
                &entries,
                Provider::Claude,
                workspace,
                prompt,
                skills,
            )?;
            if !commands.iter().any(|c| c == &skills[0].reference.name) {
                return Err(ExecutionError::new(
                    "Claude did not advertise the selected native skill command. Refresh Skills or remove the selection.",
                ));
            }
        }
        let mut content = Vec::new();
        if let Some(prior) = prior.filter(|_| !skills.is_empty()) {
            content.push(json!({"type":"text", "text":prior}));
        }
        for image in attachments.iter().filter(|a| a.is_image()) {
            let bytes = tokio::fs::read(&image.path)
                .await
                .map_err(|e| ExecutionError::with_source("Could not read image", e))?;
            if bytes.len() > 10 * 1024 * 1024 {
                return Err(ExecutionError::new("Image exceeds 10 MiB"));
            }
            let mut block =
                json!({"type":"image", "source":{"type":"base64", "media_type":image.mime_type}});
            block["source"]["data"] = Value::String(STANDARD.encode(bytes));
            content.push(block);
        }
        let mut files = String::new();
        for file in attachments {
            files.push_str(&format!(
                "\n\n[Attached file {:?}, saved at {}]",
                file.name,
                file.path.display()
            ));
        }
        if let Some(mention) = skills.first() {
            let leading = &prompt[..mention.range.start];
            if !leading.trim().is_empty() {
                content.push(json!({"type":"text", "text":leading}));
            }
            if !files.is_empty() {
                content.push(json!({"type":"text", "text":files}));
            }
            content.push(json!({"type":"text", "text":format!("/{}{}", mention.reference.name, &prompt[mention.range.end..])}));
        } else {
            // Keep the existing no-skill request shape, including history and file references.
            let text = match prior {
                Some(prior) => format!("{prior}\n\nCurrent user message:\n{prompt}{files}"),
                None => format!("{prompt}{files}"),
            };
            let mut block = json!({"type":"text"});
            block["text"] = Value::String(text);
            content.insert(0, block);
        }
        Ok(content)
    }

    async fn start(
        &self,
        startup: Option<(&Startup, Option<&str>)>,
        chat: Option<uuid::Uuid>,
    ) -> Result<(Child, ChildStdin, BufReader<ChildStdout>), ExecutionError> {
        let mut cmd = Command::new(&self.executable);
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--replay-user-messages",
            "--permission-prompt-tool",
            "stdio",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
        if let Some((startup, session)) = startup {
            cmd.current_dir(&startup.workspace).args(&startup.arguments);
            match &startup.linked_chats_token {
                Some(token) => cmd.env(crate::linked_chats::TOKEN_VARIABLE, token),
                None => cmd.env_remove(crate::linked_chats::TOKEN_VARIABLE),
            };
            if let Some(session) = session {
                cmd.args(["--resume", session]);
            }
            // By default Claude takes the first message before its MCP servers connect. A
            // new session's first message then sees no connector tools at all, so Claude
            // cannot use them for it. A resumed session's history already announced them, so
            // each one not yet connected is announced as gone, then again in full once it
            // connects: thousands of tokens that stay in the conversation for every restart
            // (issue #51). Waiting, which Claude caps, avoids both.
            cmd.env(WAIT_FOR_MCP_VARIABLE, "0");
        }
        let mut child = cmd.spawn().map_err(|e| ExecutionError::with_source("Could not start Claude Code. Install/sign in to Claude or set SMALLER_TALK_CLAUDE_BIN.", e))?;
        let mut spawned = DiagnosticEvent::new("claude", "process_spawned")
            .fact("for_turn", startup.is_some())
            .fact(
                "resumes_session",
                startup.is_some_and(|(_, session)| session.is_some()),
            );
        spawned.chat = chat;
        self.sessions.live.watch(&mut child, spawned)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ExecutionError::new("Claude stdin is unavailable"))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| ExecutionError::new("Claude stdout is unavailable"))?,
        );
        Ok((child, stdin, stdout))
    }

    async fn initialize(
        stdin: &mut ChildStdin,
        stdout: &mut BufReader<ChildStdout>,
    ) -> Result<Value, ExecutionError> {
        write(stdin, &json!({ "type": "control_request", "request_id": "initialize", "request": { "subtype": "initialize" } })).await?;
        timeout(Duration::from_secs(25), async {
            loop {
                let value = read(stdout).await?;
                if value["type"] == "control_response"
                    && value["response"]["request_id"] == "initialize"
                {
                    if value["response"]["subtype"] != "success" {
                        return Err(ExecutionError::new(format!(
                            "Claude initialization failed: {}",
                            value["response"]["error"]
                        )));
                    }
                    return Ok(value["response"]["response"].clone());
                }
                if value["type"] == "control_request" {
                    return Err(ExecutionError::new(
                        "Claude requested an unsupported interaction during startup",
                    ));
                }
            }
        })
        .await
        .map_err(|_| {
            ExecutionError::new(
                "Claude startup timed out. Check your CLI installation and sign-in.",
            )
        })?
    }

    pub(crate) async fn run(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        mut responses: mpsc::UnboundedReceiver<InteractionResponse>,
        mut controls: mpsc::UnboundedReceiver<SteerCommand>,
        catalog_updated: impl Fn(ProviderCapabilities) + Send + Sync,
    ) -> Result<(), ExecutionError> {
        let startup = self.startup(&request);
        let resume = request
            .binding
            .as_ref()
            .map(|binding| binding.native_session_id.as_str());
        let mut session_lease = match resume {
            Some(session) => Some(self.sessions.lease(session).await),
            None => None,
        };
        let mut reused = false;
        let parked = self
            .sessions
            .take(request.chat_id, resume, Some(&startup))
            .await?;
        if request.continuation
            && parked
                .as_ref()
                .is_some_and(|process| !process.watch.unread())
            && let Some(process) = parked
        {
            // A turn of this chat already read the follow-up while skipping what came before
            // its own message, so there is nothing left to show.
            DiagnosticEvent::new("claude", "follow_up_already_read")
                .chat(request.chat_id)
                .record();
            if let Some(native) = resume {
                self.sessions
                    .park(request.chat_id, native.to_owned(), startup, process)
                    .await;
            }
            return Ok(());
        }
        if request.continuation && parked.is_none() {
            // The process that started the follow-up is gone, and its words with it.
            DiagnosticEvent::new("claude", "follow_up_lost")
                .chat(request.chat_id)
                .record();
            return Ok(());
        }
        let mut process = match parked {
            Some(process) => {
                // Frames a parked process wrote while idle are still waiting to be read.
                DiagnosticEvent::new("claude", "process_reused")
                    .chat(request.chat_id)
                    .fact("age_ms", process.started_at.elapsed().as_millis() as u64)
                    .fact("buffered_frames", process.incoming.len())
                    .record();
                reused = true;
                process
            }
            None => {
                let started_at = Instant::now();
                // A new process waits for its MCP servers; say so rather than look stuck.
                let _ = events.send(ExecutionEvent::Activity(Activity::Connecting));
                let (child, mut stdin, mut stdout) = self
                    .start(Some((&startup, resume)), Some(request.chat_id))
                    .await?;
                let initialized = Self::initialize(&mut stdin, &mut stdout).await?;
                DiagnosticEvent::new("claude", "process_initialized")
                    .chat(request.chat_id)
                    .fact("startup_ms", started_at.elapsed().as_millis() as u64)
                    .fact("resumes_session", resume.is_some())
                    .record();
                if let Ok(catalog) = model_catalog(&initialized) {
                    catalog_updated(catalog);
                }
                let commands = initialized["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|command| command["name"].as_str().map(str::to_owned))
                    .collect();
                // The stdout reader stays with its child across turns.
                let (frames, incoming) = mpsc::channel(64);
                let watch = Arc::new(ProcessWatch::default());
                let reader_watch = watch.clone();
                tokio::spawn(async move {
                    loop {
                        let frame = read(&mut stdout).await;
                        if let Ok(value) = &frame {
                            reader_watch.observe(value);
                        }
                        let failed = frame.is_err();
                        if frames.send(frame).await.is_err() || failed {
                            break;
                        }
                    }
                });
                ClaudeProcess::new(child, stdin, incoming, commands, started_at, watch)
            }
        };
        let ClaudeProcess {
            stdin,
            incoming,
            commands,
            watch,
            ..
        } = &mut process;
        let mut replay_inputs = request.retry_inputs.into_iter();
        let mut replay_id: Option<String> = None;
        let initial_id = uuid::Uuid::new_v4().to_string();
        let mut inputs = inputs::Inputs::default();
        // A follow-up is a turn Claude already started by itself when background work ended;
        // this turn only shows it, so nothing is written.
        if !request.continuation {
            let content = self
                .content(
                    &request.prompt,
                    request.prior_context.as_deref(),
                    &request.attachments,
                    &request.skills,
                    &request.workspace,
                    commands,
                )
                .await?;
            let mut message = user_message(&initial_id, content);
            message["session_id"] = json!(resume);
            write(stdin, &message).await?;
            inputs.wrote(initial_id.as_str());
        }
        let _ = events.send(ExecutionEvent::Activity(Activity::Working));
        let mut usage = crate::usage::ClaudeUsage::default();
        let mut streamed_ids = HashSet::new();
        let mut pending_steer: Option<SteerCommand> = None;
        let mut controls_open = true;
        let mut replay_verified = false;
        let mut native_session = None;
        let mut interactions: VecDeque<(Interaction, Value)> = VecDeque::new();
        let mut last_progress = Instant::now();
        let mut saw_own_input = request.continuation;
        // A parked process may have written frames after its last turn ended, such as a
        // follow-up it started by itself. Until Claude acknowledges this turn's message, what
        // it sends belongs to an earlier turn and must not become this turn's reply, unless
        // showing that follow-up is what this turn is for.
        let mut acknowledged = !reused || request.continuation;
        let mut runs = delegation::TurnRuns::default();
        // Set once every message written is answered but delegated runs keep the turn open.
        let mut waiting_for_runs = false;
        let mut in_follow_up = false;
        let mut follow_up_deadline: Option<Instant> = None;
        let mut final_answer: Option<String> = None;
        let mut text = ReplyText::default();
        DiagnosticEvent::new("claude", "input_sent")
            .chat(request.chat_id)
            .fact("uuid", initial_id.as_str())
            .fact("resumes_session", resume.is_some())
            .fact("replays", replay_inputs.len())
            .fact("follow_up", request.continuation)
            .record();
        loop {
            let value = tokio::select! {
                frame = incoming.recv() => frame.ok_or_else(|| ExecutionError::new("Claude disconnected"))??,
                response = responses.recv(), if !interactions.is_empty() => {
                    let response = response.ok_or_else(|| ExecutionError::new("The chat closed while Claude was waiting for an answer"))?;
                    if interactions.front().is_some_and(|(interaction, _)| interaction.id == response.id) {
                        let (interaction, request) = interactions.pop_front().expect("matched request");
                        let transcript_answer = interaction.answered_questions(&response);
                        write_interaction_response(stdin, &request, &interaction, response).await?;
                        if let Some(answer) = transcript_answer {
                            text.new_message();
                            let _ = events.send(ExecutionEvent::QuestionAnswered(answer));
                        }
                        crate::approvals::show_interaction(&events, interactions.front().map(|(request, _)| request))?;
                        last_progress = Instant::now();
                    }
                    continue;
                }
                _ = sleep_until(follow_up_deadline.unwrap_or(last_progress)), if follow_up_deadline.is_some() && interactions.is_empty() && pending_steer.is_none() => {
                    DiagnosticEvent::new("claude", "follow_up_not_started").chat(request.chat_id).record();
                    break;
                }
                _ = sleep_until(last_progress + TURN_INACTIVITY_LIMIT), if interactions.is_empty() => {
                    return Err(ExecutionError::new("Claude stopped sending progress for 10 minutes. Review any partial response before retrying."));
                }
                command = controls.recv(), if controls_open && pending_steer.is_none() && interactions.is_empty() => {
                    let Some(command) = command else { controls_open = false; continue; };
                    if !replay_verified { let _ = command.result.send(SteerOutcome::Rejected("This Claude version has not verified input acknowledgements. The message remains queued.".into())); continue; }
                    if let Err(error) = crate::steering::validate(&command.input).await { let _ = command.result.send(SteerOutcome::Rejected(error.to_string())); continue; }
                    let content = match self.content(&command.input.prompt, None, &command.input.attachments, &command.input.skills, &request.workspace, commands).await {
                        Ok(content) => content,
                        Err(error) => { let _ = command.result.send(SteerOutcome::Rejected(error.to_string())); continue; }
                    };
                    write(stdin, &user_message(&command.input.id.to_string(), content)).await?;
                    inputs.wrote(command.input.id.to_string());
                    follow_up_deadline = None;
                    pending_steer = Some(command);
                    continue;
                }
            };
            last_progress = Instant::now();
            let turn_frame = watch.read(&value);
            if !acknowledged {
                acknowledged = (value["type"] == "command_lifecycle"
                    && value["command_uuid"].as_str() == Some(initial_id.as_str()))
                    || (value["type"] == "user"
                        && value["uuid"].as_str() == Some(initial_id.as_str()));
                // Questions still need answers, or Claude would never reach this message.
                let question = matches!(
                    value["type"].as_str(),
                    Some("control_request" | "control_cancel_request")
                );
                if !acknowledged && !question {
                    DiagnosticEvent::new("claude", "earlier_frame_skipped")
                        .chat(request.chat_id)
                        .fact("type", value["type"].as_str().unwrap_or(""))
                        .fact("subtype", value["subtype"].as_str().unwrap_or(""))
                        .record();
                    continue;
                }
            }
            saw_own_input |=
                value["type"] == "user" && value["uuid"].as_str() == Some(initial_id.as_str());
            for change in plan::plan_changes(&value) {
                let _ = events.send(ExecutionEvent::PlanChanged(change));
            }
            usage.observe(&value, &events);
            inputs.observe(&value);
            for change in runs.observe(&value, delegation::delegation_changes(&value)) {
                let _ = events.send(ExecutionEvent::DelegationChanged(change));
            }
            if waiting_for_runs {
                // A turn for a message the user wrote meanwhile is not a follow-up; it shows
                // as its own message once its input is acknowledged.
                if value["type"] == "system" && value["subtype"] == "init" && !inputs.in_progress()
                {
                    // Claude started a follow-up turn; its words continue the same reply.
                    in_follow_up = true;
                    follow_up_deadline = None;
                    text.separate();
                } else if follow_up_deadline.is_none()
                    && !in_follow_up
                    && inputs.done()
                    && !runs.running()
                    && runs.follow_up_owed()
                {
                    follow_up_deadline = Some(Instant::now() + FOLLOW_UP_GRACE);
                }
            }
            if value["type"] != "stream_event" {
                record_frame(
                    &value,
                    request.chat_id,
                    &initial_id,
                    saw_own_input,
                    inputs.outstanding(),
                    &crate::linked_chats::server_name(&request.workspace),
                );
            }
            if value["type"] == "system" && value["subtype"] == "init" {
                let mode = match value["permissionMode"].as_str() {
                    Some("default" | "manual") => Some(PermissionMode::Supervised),
                    Some("acceptEdits") => Some(PermissionMode::AcceptEdits),
                    Some("auto") => Some(PermissionMode::Auto),
                    Some("bypassPermissions") => Some(PermissionMode::FullAccess),
                    _ => None,
                };
                if let Some(mode) = mode {
                    let _ = events.send(ExecutionEvent::Permissions(mode));
                }
            }
            if value["type"] == "user" {
                if value["uuid"].as_str() == Some(initial_id.as_str()) {
                    replay_verified = replay_inputs.as_slice().is_empty() && replay_id.is_none();
                    let _ = events.send(ExecutionEvent::SteeringAvailable(replay_verified));
                }
                if replay_inputs.as_slice().is_empty()
                    && replay_id
                        .as_deref()
                        .is_some_and(|id| value["uuid"].as_str() == Some(id))
                {
                    replay_verified = true;
                    let _ = events.send(ExecutionEvent::SteeringAvailable(true));
                }
                if pending_steer.as_ref().is_some_and(|command| {
                    value["uuid"].as_str() == Some(command.input.id.to_string().as_str())
                }) {
                    let command = pending_steer.take().expect("matching input");
                    text.new_message();
                    let _ = events.send(ExecutionEvent::InputAccepted(command.input));
                    let _ = command.result.send(SteerOutcome::Accepted);
                }
            }
            if native_session.is_none()
                && let Some(session) = value["session_id"].as_str()
                && !session.is_empty()
            {
                if session_lease.is_none() {
                    session_lease = Some(self.sessions.lease(session).await);
                }
                let _ = events.send(ExecutionEvent::BindingEstablished(ExecutionBinding {
                    instructions_fingerprint: None,
                    adapter_key: "claude".into(),
                    native_session_id: session.into(),
                }));
                native_session = Some(session.to_owned());
            }
            match value["type"].as_str() {
                Some("stream_event") => {
                    let event = &value["event"];
                    match event["type"].as_str() {
                        Some("message_start") => {
                            if let Some(id) = event["message"]["id"].as_str() {
                                streamed_ids.insert(id.to_owned());
                            }
                        }
                        Some("content_block_start") => {
                            let activity = match event["content_block"]["type"].as_str() {
                                Some("thinking") => Activity::Thinking,
                                Some("text") => Activity::Responding,
                                _ => Activity::Working,
                            };
                            let _ = events.send(ExecutionEvent::Activity(activity));
                        }
                        Some("content_block_delta") => match event["delta"]["type"].as_str() {
                            Some("text_delta") => {
                                let _ = events.send(ExecutionEvent::Activity(Activity::Responding));
                                if let Some(delta) = event["delta"]["text"].as_str() {
                                    text.send(&events, delta);
                                }
                            }
                            Some("thinking_delta") => {
                                let _ = events.send(ExecutionEvent::Activity(Activity::Thinking));
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                // A subagent's frames carry the call that started it. Its words are how it
                // worked, not part of the reply, and its failure is its run's, not the turn's.
                Some("assistant") if value["parent_tool_use_id"].is_null() => {
                    let id = value["message"]["id"].as_str().unwrap_or("");
                    if !streamed_ids.contains(id) {
                        for block in value["message"]["content"].as_array().into_iter().flatten() {
                            if block["type"] == "text"
                                && let Some(block) = block["text"].as_str()
                            {
                                text.send(&events, block);
                            }
                        }
                    }
                    if let Some(error) = value["error"].as_str() {
                        return Err(ExecutionError::new(format!(
                            "Claude: {error}. Check `claude auth status`."
                        )));
                    }
                }
                Some("control_request") => {
                    if allow_linked_chat_tool(stdin, &value, &startup, &request.settings).await? {
                        continue;
                    }
                    let Some(mut interaction) = read_interaction(stdin, &value, &events).await?
                    else {
                        continue;
                    };
                    mark_start_chat(&mut interaction, &value, &startup);
                    interactions.push_back((interaction, value));
                    if interactions.len() == 1 {
                        crate::approvals::show_interaction(
                            &events,
                            interactions.front().map(|(request, _)| request),
                        )?;
                    }
                }
                Some("control_cancel_request") => {
                    let Some(id) = value["request_id"].as_str() else {
                        continue;
                    };
                    let was_visible = interactions
                        .front()
                        .is_some_and(|(interaction, _)| interaction.id == id);
                    interactions.retain(|(interaction, _)| interaction.id != id);
                    if was_visible {
                        let _ = events.send(ExecutionEvent::InteractionResolved(id.to_owned()));
                        crate::approvals::show_interaction(
                            &events,
                            interactions.front().map(|(request, _)| request),
                        )?;
                    }
                }
                // Several background tasks ending together start one turn each, and all but one
                // end at once with nothing to say. The follow-up shown is the one that acts.
                Some("result")
                    if request.continuation && turn_frame == session::TurnFrame::EndedEmpty =>
                {
                    DiagnosticEvent::new("claude", "empty_follow_up_skipped")
                        .chat(request.chat_id)
                        .record();
                }
                Some("result") => {
                    if value["is_error"].as_bool() == Some(true) {
                        return Err(ExecutionError::new(format!(
                            "Claude turn failed: {}",
                            value["result"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| value["errors"].to_string())
                        )));
                    }
                    let answered = inputs.result(&value);
                    in_follow_up = false;
                    if delegation::closes_follow_up(&value) || (!answered && waiting_for_runs) {
                        runs.follow_up_ended();
                    } else if !answered {
                        DiagnosticEvent::new("claude", "unclaimed_result")
                            .chat(request.chat_id)
                            .record();
                    }
                    if inputs.done() {
                        if let Some(replay) = replay_inputs.next() {
                            replay_verified = false;
                            replay_id = Some(replay.id.to_string());
                            let _ = events.send(ExecutionEvent::SteeringAvailable(false));
                            let _ = events.send(ExecutionEvent::TextSnapshot(String::new()));
                            let content = self
                                .content(
                                    &replay.prompt,
                                    None,
                                    &replay.attachments,
                                    &replay.skills,
                                    &request.workspace,
                                    commands,
                                )
                                .await?;
                            write(stdin, &user_message(&replay.id.to_string(), content)).await?;
                            inputs.wrote(replay.id.to_string());
                            continue;
                        }

                        final_answer = value["result"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned);
                        // Background runs end after this result; each end makes Claude start
                        // a follow-up turn by itself. Read on, so they belong to this turn.
                        if runs.running() || runs.follow_up_owed() {
                            if !waiting_for_runs {
                                let _ = events.send(ExecutionEvent::Activity(Activity::Working));
                            }
                            waiting_for_runs = true;
                            if !runs.running() {
                                follow_up_deadline = Some(Instant::now() + FOLLOW_UP_GRACE);
                            }
                            DiagnosticEvent::new("claude", "turn_waits_for_runs")
                                .chat(request.chat_id)
                                .fact("runs_running", runs.running())
                                .fact("follow_up_owed", runs.follow_up_owed())
                                .record();
                            continue;
                        }
                        break;
                    }
                }
                Some("system") if value["subtype"] == "error" => {
                    return Err(ExecutionError::new(format!("Claude: {}", value["message"])));
                }
                _ => {}
            }
        }
        if !request.settings.plan_mode
            && let Some(text) = final_answer
        {
            let _ = events.send(ExecutionEvent::FinalAnswerText(text));
        }
        let settled = pending_steer.is_none() && interactions.is_empty();
        DiagnosticEvent::new("claude", "turn_frames_done")
            .chat(request.chat_id)
            .fact("settled", settled)
            .fact("saw_own_input", saw_own_input)
            .fact("outstanding_results", inputs.outstanding())
            .fact("open_interactions", interactions.len())
            .fact("pending_steer", pending_steer.is_some())
            .record();
        if let Some(command) = pending_steer {
            let _ = command.result.send(SteerOutcome::Uncertain(
                "Claude finished without acknowledging the message. Review the conversation."
                    .into(),
            ));
        }
        while let Ok(command) = controls.try_recv() {
            let _ = command.result.send(SteerOutcome::NotRunning);
        }
        if settled
            && let Some(native_session) = native_session.or_else(|| resume.map(str::to_owned))
        {
            self.sessions
                .park(request.chat_id, native_session, startup, process)
                .await;
        }
        Ok(())
    }
}

/// The reply's text as it is sent, so the words of a follow-up turn start a new paragraph.
#[derive(Default)]
struct ReplyText {
    written: bool,
    separate: bool,
}

impl ReplyText {
    fn send(&mut self, events: &mpsc::UnboundedSender<ExecutionEvent>, text: &str) {
        if std::mem::take(&mut self.separate) && self.written {
            let _ = events.send(ExecutionEvent::TextDelta("\n\n".into()));
        }
        self.written |= !text.is_empty();
        let _ = events.send(ExecutionEvent::TextDelta(text.into()));
    }
    fn separate(&mut self) {
        self.separate = true;
    }
    /// The user wrote in the middle of the turn; what follows is a new message.
    fn new_message(&mut self) {
        *self = Self::default();
    }
}

#[async_trait]
impl ExecutionAdapter for ClaudeAdapter {
    async fn compact(
        &self,
        request: smaller_talk_application::CompactionRequest,
    ) -> Result<smaller_talk_application::CompactionOutcome, ExecutionError> {
        let session = request.binding.native_session_id.clone();
        let execution = ExecutionRequest {
            continuation: false,
            chat_id: request.chat_id,
            binding: Some(request.binding),
            workspace: request.workspace,
            settings: request.settings,
            instructions: request.instructions,
            prompt: String::new(),
            attachments: vec![],
            skills: vec![],
            retry_inputs: vec![],
            prior_context: None,
            linked_chats: None,
        };
        let _lease = self.sessions.lease(&session).await;
        self.sessions
            .take(execution.chat_id, Some(&session), None)
            .await?;
        let startup = self.startup(&execution);
        let (mut child, mut stdin, mut stdout) = self
            .start(Some((&startup, Some(&session))), Some(request.chat_id))
            .await?;
        // The ordinary adapter drains stderr in start(); initialization has the same 25s deadline.
        Self::initialize(&mut stdin, &mut stdout).await?;
        let result = timeout(Duration::from_secs(180), async {
            write(&mut stdin, &json!({"uuid":uuid::Uuid::new_v4().to_string(),"type":"user","session_id":session,"parent_tool_use_id":null,"message":{"role":"user","content":"/compact"}})).await?;
            let mut compacted = false;
            loop {
                let value = read(&mut stdout).await?;
                if value["type"] == "system" && value["subtype"] == "compact_boundary" { compacted = true; }
                if value["type"] == "control_request" { return Err(ExecutionError::new("Claude requested an unexpected interaction during compaction.")); }
                if value["type"] == "system" && value["subtype"] == "error" { return Err(ExecutionError::new(format!("Claude compaction failed: {}", value["message"]))); }
                if value["type"] == "result" {
                    let reason = value["result"].as_str().unwrap_or_default();
                    if value["is_error"] == true { return Err(ExecutionError::new(format!("Claude compaction failed: {reason}"))); }
                    if compacted { return Ok(smaller_talk_application::CompactionOutcome::Compacted); }
                    if reason.to_lowercase().contains("not enough") || reason.to_lowercase().contains("nothing to compact") {
                        return Ok(smaller_talk_application::CompactionOutcome::NothingToCompact(reason.into()));
                    }
                    return Err(ExecutionError::new(format!("Claude did not confirm context compaction. {reason}")));
                }
            }
        }).await.unwrap_or_else(|_| Err(ExecutionError::new("Claude compaction timed out; its outcome is uncertain. Review the session before trying again.")));
        let _ = child.kill().await;
        let _ = child.wait().await;
        result
    }

    async fn capabilities(
        &self,
        _provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        let (mut child, mut stdin, mut stdout) = self.start(None, None).await?;
        let data = Self::initialize(&mut stdin, &mut stdout).await?;
        drop(stdin);
        if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        model_catalog(&data)
    }
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        let (_, responses) = mpsc::unbounded_channel();
        let (_, controls) = mpsc::unbounded_channel();
        self.run(request, events, responses, controls, |_| {}).await
    }
    async fn execute_controlled(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        responses: mpsc::UnboundedReceiver<InteractionResponse>,
        controls: mpsc::UnboundedReceiver<SteerCommand>,
    ) -> Result<(), ExecutionError> {
        self.run(request, events, responses, controls, |_| {}).await
    }
    async fn execute_interactive(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        responses: mpsc::UnboundedReceiver<InteractionResponse>,
    ) -> Result<(), ExecutionError> {
        let (_, controls) = mpsc::unbounded_channel();
        self.run(request, events, responses, controls, |_| {}).await
    }
}

fn model_catalog(data: &Value) -> Result<ProviderCapabilities, ExecutionError> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for model in data["models"].as_array().into_iter().flatten() {
        let id = model["resolvedModel"]
            .as_str()
            .or_else(|| model["value"].as_str())
            .ok_or_else(|| ExecutionError::new("Claude returned a model without an identifier"))?;
        if !seen.insert(id.to_owned()) {
            continue;
        }
        models.push(ModelCapability {
            id: id.into(),
            label: if model["value"] == "default" {
                let name = model["description"]
                    .as_str()
                    .and_then(|s| s.split('·').next())
                    .unwrap_or(id)
                    .trim();
                format!("{name} (default)")
            } else {
                model["displayName"].as_str().unwrap_or(id).into()
            },
            efforts: model["supportedEffortLevels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            efforts_known: true,
            default_effort: None,
            images: true,
            is_default: model["value"] == "default",
        });
    }
    if models.is_empty() {
        return Err(ExecutionError::new(
            "Claude Code did not advertise supported models. Update the CLI and check `claude auth status`.",
        ));
    }
    Ok(ProviderCapabilities {
        provider: Provider::Claude,
        models,
    })
}

fn claude_permission_mode(settings: &ExecutionSettings) -> Option<&'static str> {
    if settings.plan_mode {
        return Some("plan");
    }
    match settings.permission_mode() {
        PermissionMode::ProviderDefault => None,
        PermissionMode::Supervised => Some("default"),
        PermissionMode::AcceptEdits => Some("acceptEdits"),
        PermissionMode::Auto => Some("auto"),
        PermissionMode::FullAccess => Some("bypassPermissions"),
    }
}

/// Answer a request to use one of the app's own linked-chat tools without asking the user,
/// where the rules allow it. The tools enforce every rule themselves.
async fn allow_linked_chat_tool(
    stdin: &mut ChildStdin,
    value: &Value,
    startup: &Startup,
    settings: &ExecutionSettings,
) -> Result<bool, ExecutionError> {
    let request = &value["request"];
    let Some(server) = startup.linked_chats_server() else {
        return Ok(false);
    };
    let Some(tool) = request["tool_name"]
        .as_str()
        .and_then(|name| name.strip_prefix(&format!("mcp__{server}__")))
    else {
        return Ok(false);
    };
    if request["subtype"] != "can_use_tool" || !crate::linked_chats::auto_approves(tool, settings) {
        return Ok(false);
    }
    let Some(id) = value["request_id"].as_str() else {
        return Ok(false);
    };
    write(stdin, &json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": { "behavior": "allow", "updatedInput": request["input"] } } })).await?;
    Ok(true)
}

/// Give a request for the app's own `start_chat` tool its dedicated card.
fn mark_start_chat(interaction: &mut Interaction, value: &Value, startup: &Startup) {
    let InteractionKind::Approval(presentation) = &mut interaction.kind else {
        return;
    };
    let Some(server) = startup.linked_chats_server() else {
        return;
    };
    let request = &value["request"];
    if let Some(tool) = request["tool_name"]
        .as_str()
        .and_then(|name| name.strip_prefix(&format!("mcp__{server}__")))
    {
        presentation.linked_chat =
            crate::linked_chats::start_chat_preview(&server, tool, &request["input"]).map(Box::new);
    }
}

async fn read_interaction(
    stdin: &mut ChildStdin,
    value: &Value,
    events: &mpsc::UnboundedSender<ExecutionEvent>,
) -> Result<Option<Interaction>, ExecutionError> {
    let id = value["request_id"]
        .as_str()
        .ok_or_else(|| ExecutionError::new("Claude interaction has no request ID"))?
        .to_owned();
    let request = &value["request"];
    if request["subtype"] == "elicitation" {
        let elicitation = crate::elicitation::Elicitation {
            server: &request["mcp_server_name"],
            message: &request["message"],
            mode: &request["mode"],
            url: &request["url"],
            elicitation_id: &request["elicitation_id"],
            schema: &request["requested_schema"],
            property_order: &request["property_order"],
        };
        return match crate::elicitation::interaction(id.clone(), &elicitation) {
            Ok(interaction) => Ok(Some(interaction)),
            Err(reason) => {
                write(
                    stdin,
                    &elicitation_response(&id, crate::elicitation::cancel()),
                )
                .await?;
                let _ = events.send(ExecutionEvent::Notice(format!(
                    "Smaller Talk cancelled a request from an MCP server: {reason}."
                )));
                Ok(None)
            }
        };
    }
    if request["subtype"] != "can_use_tool" {
        write(stdin, &json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": "Unsupported interaction" } })).await?;
        return Err(ExecutionError::new(format!(
            "Unsupported Claude interaction: {}",
            request["subtype"]
        )));
    }
    let input = &request["input"];
    let tool = request["tool_name"].as_str().unwrap_or("Tool");
    let kind = match tool {
        "AskUserQuestion" => {
            InteractionKind::Questions(crate::codex::parse_questions(&input["questions"]))
        }
        "ExitPlanMode" => InteractionKind::LeavePlan {
            detail: input["plan"]
                .as_str()
                .unwrap_or("Allow Claude to leave Plan mode and continue with this plan?")
                .into(),
        },
        _ => InteractionKind::Approval(crate::approvals::present(tool, input, false)),
    };
    if matches!(&kind, InteractionKind::Questions(questions) if questions.is_empty()) {
        return Err(ExecutionError::new("Claude sent an empty question request"));
    }
    Ok(Some(Interaction {
        id,
        title: if matches!(kind, InteractionKind::Questions(_)) {
            "A question from Claude".into()
        } else {
            format!("Claude requests {tool}")
        },
        kind,
        deferred: false,
    }))
}

fn elicitation_response(id: &str, result: Value) -> Value {
    json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": result } })
}

async fn write_interaction_response(
    stdin: &mut ChildStdin,
    value: &Value,
    interaction: &Interaction,
    answer: InteractionResponse,
) -> Result<(), ExecutionError> {
    let input = &value["request"]["input"];
    let id = &interaction.id;
    if crate::elicitation::is_elicitation(&interaction.kind) {
        return write(
            stdin,
            &elicitation_response(id, crate::elicitation::reply(&answer)),
        )
        .await;
    }
    let questions = matches!(interaction.kind, InteractionKind::Questions(_));
    let response = if answer.approved || questions {
        let mut updated = input.clone();
        if questions {
            let answers: serde_json::Map<String, Value> = answer
                .answers
                .into_iter()
                .map(|(id, values)| (id, json!(values.join(", "))))
                .collect();
            updated["answers"] = json!(answers);
        }
        json!({ "behavior": "allow", "updatedInput": updated })
    } else {
        json!({ "behavior": "deny", "message": "The user declined this request." })
    };
    write(stdin, &json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } })).await?;
    Ok(())
}

// Move the blocks into the frame so base64 images are never copied by json!().
fn user_message(id: &str, content: Vec<Value>) -> Value {
    let mut frame =
        json!({"type":"user", "uuid":id, "message":{"role":"user"}, "parent_tool_use_id":null});
    frame["message"]["content"] = Value::Array(content);
    frame
}

async fn write(stdin: &mut ChildStdin, value: &Value) -> Result<(), ExecutionError> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| ExecutionError::with_source("Could not encode Claude input", e))?;
    bytes.push(b'\n');
    stdin
        .write_all(&bytes)
        .await
        .map_err(|e| ExecutionError::with_source("Could not write to Claude", e))?;
    stdin
        .flush()
        .await
        .map_err(|e| ExecutionError::with_source("Could not flush Claude input", e))
}
async fn read(stdout: &mut BufReader<ChildStdout>) -> Result<Value, ExecutionError> {
    let mut line = String::new();
    if stdout
        .read_line(&mut line)
        .await
        .map_err(|e| ExecutionError::with_source("Could not read Claude output", e))?
        == 0
    {
        return Err(ExecutionError::new(
            "Claude closed its output before completing. Check `claude auth status`.",
        ));
    }
    serde_json::from_str(&line)
        .map_err(|e| ExecutionError::with_source("Claude returned invalid JSON", e))
}

/// The names of the tools an assistant message calls, for the log. Built-in tools and the app's
/// own are named; any other MCP tool, whose name belongs to the user's setup, is recorded as
/// `mcp`.
fn tool_names<'a>(blocks: impl Iterator<Item = &'a Value>, app_server: &str) -> Vec<String> {
    let own = format!("mcp__{app_server}__");
    blocks
        .filter(|b| b["type"] == "tool_use")
        .filter_map(|b| b["name"].as_str())
        .map(|name| match name.strip_prefix("mcp__") {
            None => name.to_owned(),
            Some(_) if name.starts_with(&own) => name.to_owned(),
            Some(_) => "mcp".to_owned(),
        })
        .collect()
}

/// The app's own tools in a tool list, by their full names.
fn app_tool_names<'a>(tools: impl Iterator<Item = &'a str>, app_server: &str) -> Vec<String> {
    let own = format!("mcp__{app_server}__");
    tools
        .filter(|t| t.starts_with(&own))
        .map(str::to_owned)
        .collect()
}

/// Records one Claude frame by structure only. Free text goes to `detail`, and only for errors
/// and background-task summaries.
fn record_frame(
    value: &Value,
    chat: uuid::Uuid,
    own_input: &str,
    saw_own_input: bool,
    outstanding_results: usize,
    app_server: &str,
) {
    let kind = value["type"].as_str().unwrap_or("unknown");
    let mut event = DiagnosticEvent::new("claude", "frame")
        .chat(chat)
        .fact("type", kind)
        .fact("before_own_input", !saw_own_input)
        .fact("outstanding_results", outstanding_results);
    let subtype = value["subtype"].as_str();
    if let Some(subtype) = subtype {
        event = event.fact("subtype", subtype);
    }
    let blocks = value["message"]["content"].as_array();
    let block_types = || {
        blocks
            .into_iter()
            .flatten()
            .filter_map(|b| b["type"].as_str())
            .collect::<Vec<_>>()
    };
    match kind {
        "user" => {
            event = event
                .fact("own_input", value["uuid"].as_str() == Some(own_input))
                .fact("replay", value["isReplay"].as_bool().unwrap_or(false))
                .fact("subagent", !value["parent_tool_use_id"].is_null())
                .fact("blocks", block_types());
        }
        "assistant" => {
            let text_chars: usize = blocks
                .into_iter()
                .flatten()
                .filter_map(|b| b["text"].as_str())
                .map(|t| t.chars().count())
                .sum();
            event = event
                .fact(
                    "message",
                    value["message"]["id"].as_str().unwrap_or_default(),
                )
                .fact("subagent", !value["parent_tool_use_id"].is_null())
                .fact("blocks", block_types())
                .fact("text_chars", text_chars);
            let tools = tool_names(blocks.into_iter().flatten(), app_server);
            if !tools.is_empty() {
                event = event.fact("tools", tools);
            }
            // The API's own count of what this request sent, so a log shows exactly how much
            // a change such as a process restart added to the conversation.
            let usage = &value["message"]["usage"];
            if usage.is_object() {
                let count = |key: &str| usage[key].as_u64().unwrap_or(0);
                event = event
                    .fact(
                        "context_tokens",
                        count("input_tokens")
                            + count("cache_creation_input_tokens")
                            + count("cache_read_input_tokens"),
                    )
                    .fact("cache_write_tokens", count("cache_creation_input_tokens"));
            }
            if let Some(error) = value["error"].as_str() {
                event = event.fact("error", error);
            }
        }
        "result" => {
            let is_error = value["is_error"].as_bool() == Some(true);
            event = event
                .fact("is_error", is_error)
                .fact(
                    "result_chars",
                    value["result"].as_str().map_or(0, |t| t.chars().count()),
                )
                .fact("num_turns", value["num_turns"].clone())
                .fact("duration_ms", value["duration_ms"].clone())
                .fact("stop_reason", value["stop_reason"].clone())
                .fact("cost_usd", value["total_cost_usd"].clone());
            if is_error {
                event = event.detail(
                    value["result"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value["errors"].to_string()),
                );
            }
        }
        "system" => {
            for key in [
                "task_id",
                "tool_use_id",
                "status",
                "is_backgrounded",
                "owned_by_subagent",
                "model",
                "permissionMode",
                "claude_code_version",
            ] {
                if let Some(field) = value.get(key).filter(|v| !v.is_null()) {
                    event = event.fact(key, field.clone());
                }
            }
            if let Some(tools) = value["tools"].as_array() {
                event = event.fact("tools", tools.len());
                if subtype == Some("init") {
                    event = event.fact(
                        "app_tools",
                        app_tool_names(tools.iter().filter_map(Value::as_str), app_server),
                    );
                }
            }
            if let Some(servers) = value["mcp_servers"].as_array() {
                if subtype == Some("init") {
                    let status = servers
                        .iter()
                        .find(|s| s["name"].as_str() == Some(app_server))
                        .map_or("absent", |s| s["status"].as_str().unwrap_or("unknown"));
                    event = event.fact("app_server_status", status);
                }
                let unavailable = servers
                    .iter()
                    .filter(|s| s["status"].as_str() != Some("connected"))
                    .count();
                event = event
                    .fact("mcp_servers", servers.len())
                    .fact("mcp_servers_unavailable", unavailable);
            }
            match subtype {
                Some("error") => event = event.detail(value["message"].to_string()),
                Some("task_notification") => {
                    if let Some(summary) = value["summary"].as_str().filter(|s| !s.is_empty()) {
                        event = event.detail(summary.to_owned());
                    }
                }
                _ => {}
            }
        }
        "control_request" => {
            if let Some(request) = value["request"]["subtype"].as_str() {
                event = event.fact("request", request);
            }
        }
        _ => {}
    }
    event.record();
}

#[cfg(test)]
mod diagnostics_tests {
    use super::*;

    #[test]
    fn tool_names_keep_built_in_and_app_tools_and_hide_other_mcp_tools() {
        let blocks = [
            json!({"type": "text", "text": "hi"}),
            json!({"type": "tool_use", "name": "ToolSearch", "input": {"query": "secret"}}),
            json!({"type": "tool_use", "name": "Agent", "input": {}}),
            json!({"type": "tool_use", "name": "mcp__smaller_talk_chats__start_chat", "input": {}}),
            json!({"type": "tool_use", "name": "mcp__acme_crm__find_customers", "input": {}}),
        ];
        assert_eq!(
            tool_names(blocks.iter(), "smaller_talk_chats"),
            [
                "ToolSearch",
                "Agent",
                "mcp__smaller_talk_chats__start_chat",
                "mcp"
            ]
        );
    }

    #[test]
    fn app_tools_are_picked_out_of_a_tool_list_by_the_apps_server_name() {
        let tools = [
            "Bash",
            "mcp__smaller_talk_chats__start_chat",
            "mcp__smaller_talk_chats_2__start_chat",
            "mcp__other__thing",
        ];
        assert_eq!(
            app_tool_names(tools.into_iter(), "smaller_talk_chats"),
            ["mcp__smaller_talk_chats__start_chat"]
        );
        assert_eq!(
            app_tool_names(tools.into_iter(), "smaller_talk_chats_2"),
            ["mcp__smaller_talk_chats_2__start_chat"]
        );
    }
}
