//! A turn's updates and requests, translated into the application's events.
use super::Acp;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use smaller_talk_application::{
    CompactionOutcome, ExecutionError, ExecutionEvent, ExecutionRequest,
};
use smaller_talk_domain::*;
use std::{collections::VecDeque, time::Duration};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};

const INACTIVITY_LIMIT: Duration = Duration::from_secs(600);

enum Pending {
    Permission(Value),
    /// Each question's key and offered `(label, value)` pairs, and whether it takes others.
    Questions(Vec<Field>),
}

struct Field {
    key: String,
    options: Vec<(String, Value)>,
    multiple: bool,
    custom: bool,
}

#[derive(Default)]
struct Reply {
    /// Text of each native message, joined as paragraphs.
    messages: Vec<(String, String)>,
}

impl Reply {
    fn push(&mut self, message: &str, delta: &str) -> ExecutionEvent {
        if let Some((id, text)) = self.messages.last_mut()
            && id == message
        {
            text.push_str(delta);
            return ExecutionEvent::TextDelta(delta.into());
        }
        self.messages.push((message.into(), delta.into()));
        if self.messages.len() == 1 {
            ExecutionEvent::TextDelta(delta.into())
        } else {
            let texts: Vec<_> = self.messages.iter().map(|(_, t)| t.as_str()).collect();
            ExecutionEvent::TextSnapshot(texts.join("\n\n"))
        }
    }
}

/// Send the prompt and follow it to its end.
pub(crate) async fn run(
    acp: &mut Acp,
    session: &str,
    prompt: Vec<Value>,
    request: &ExecutionRequest,
    events: &mpsc::UnboundedSender<ExecutionEvent>,
    mut responses: mpsc::UnboundedReceiver<InteractionResponse>,
) -> Result<(), ExecutionError> {
    let provider = acp.provider;
    let label = provider.label();
    let server = request
        .linked_chats
        .as_ref()
        .map(|_| crate::linked_chats::server_name(&request.workspace));
    let turn = acp
        .send(
            "session/prompt",
            json!({"sessionId": session, "prompt": prompt}),
        )
        .await?;
    if provider == Provider::Gemini {
        acp.active_prompt = Some(session.into());
    }
    let _ = events.send(ExecutionEvent::Activity(Activity::Working));
    let mut reply = Reply::default();
    let mut permission_declined = false;
    let mut waiting: VecDeque<(Interaction, Value, Pending)> = VecDeque::new();
    let mut last_progress = Instant::now();
    loop {
        let frame = tokio::select! {
            frame = acp.next() => frame?,
            response = responses.recv(), if !waiting.is_empty() => {
                let response = response.ok_or_else(|| {
                    ExecutionError::new(format!("The chat closed while {label} was waiting for an answer"))
                })?;
                if waiting.front().is_some_and(|(i, _, _)| i.id == response.id) {
                    let (interaction, id, pending) = waiting.pop_front().expect("matched");
                    let result = match pending {
                        Pending::Permission(options) => {
                            permission_declined |= provider == Provider::Gemini && !response.approved;
                            permission(provider, &options, response.approved)
                        }
                        Pending::Questions(fields) => answer(&fields, &response),
                    };
                    acp.respond(&id, result).await?;
                    acp.pending_permissions.retain(|request| request != &id);
                    if let Some(answered) = interaction.answered_questions(&response) {
                        let _ = events.send(ExecutionEvent::QuestionAnswered(answered));
                    }
                    crate::approvals::show_interaction(events, waiting.front().map(|w| &w.0))?;
                    last_progress = Instant::now();
                }
                continue;
            }
            _ = tokio::time::sleep_until(last_progress + INACTIVITY_LIMIT), if waiting.is_empty() => {
                return Err(ExecutionError::new(format!("{label} stopped sending progress for 10 minutes. Review any partial response before retrying.")));
            }
        };
        last_progress = Instant::now();
        let Some(method) = frame["method"].as_str() else {
            if frame["id"] != turn {
                continue;
            }
            acp.active_prompt = None;
            acp.pending_permissions.clear();
            if frame.get("error").is_some() {
                return Err(acp.rpc_error(&frame));
            }
            match frame["result"]["stopReason"].as_str() {
                Some("end_turn") => break,
                reason => {
                    return Err(ExecutionError::new(format!(
                        "{label} ended the turn early ({}).",
                        reason.unwrap_or("no reason given")
                    )));
                }
            }
        };
        let params = &frame["params"];
        if params["sessionId"].as_str().is_some_and(|s| s != session) {
            if let Some(id) = frame.get("id") {
                acp.refuse(id).await?;
            }
            continue;
        }
        if let Some(id) = frame.get("id") {
            let asked = match method {
                "session/request_permission" => {
                    let call = &params["toolCall"];
                    let tool = server.as_deref().and_then(|server| {
                        let name = call["name"].as_str()?;
                        name.strip_prefix(&format!("{server}_"))
                            .or_else(|| name.strip_prefix(&format!("mcp__{server}__")))
                    });
                    let allowed = request.settings.permission_mode() == PermissionMode::FullAccess
                        || tool.is_some_and(|tool| {
                            crate::linked_chats::auto_approves(tool, &request.settings)
                        });
                    if allowed {
                        acp.respond(id, permission(provider, &params["options"], true))
                            .await?;
                        continue;
                    }
                    if provider == Provider::Gemini {
                        acp.pending_permissions.push(id.clone());
                    }
                    let linked = server.as_deref().zip(tool).and_then(|(server, tool)| {
                        crate::linked_chats::start_chat_preview(server, tool, &call["rawInput"])
                    });
                    (
                        approval(provider, id, call, linked),
                        Pending::Permission(params["options"].clone()),
                    )
                }
                "elicitation/create" => match questions(label, id, params) {
                    Some((interaction, fields)) => (interaction, Pending::Questions(fields)),
                    None => {
                        acp.respond(id, json!({"action": "cancel"})).await?;
                        let _ = events.send(ExecutionEvent::Notice(format!(
                            "{label} asked for something Smaller Talk cannot show."
                        )));
                        continue;
                    }
                },
                _ => {
                    acp.refuse(id).await?;
                    continue;
                }
            };
            waiting.push_back((asked.0, id.clone(), asked.1));
            if waiting.len() == 1 {
                crate::approvals::show_interaction(events, waiting.front().map(|w| &w.0))?;
            }
            continue;
        }
        let update = &params["update"];
        // A subagent's words are not part of the reply.
        let child = !update["_meta"]["opencode/child-session"].is_null();
        match update["sessionUpdate"].as_str() {
            Some("usage_update") if !child => {
                crate::usage::context(events, update["used"].as_u64(), update["size"].as_u64());
            }
            Some("agent_message_chunk") if !child => {
                if let Some(text) = update["content"]["text"].as_str() {
                    let _ = events.send(ExecutionEvent::Activity(Activity::Responding));
                    let message = update["messageId"].as_str().unwrap_or_default();
                    let _ = events.send(reply.push(message, text));
                }
            }
            Some("agent_thought_chunk") => {
                let _ = events.send(ExecutionEvent::Activity(Activity::Thinking));
            }
            Some("tool_call" | "tool_call_update") => {
                if waiting.is_empty() {
                    let _ = events.send(ExecutionEvent::Activity(Activity::Working));
                }
            }
            Some("plan") if !child => {
                let steps = update["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| {
                        Some(PlanStep {
                            text: entry["content"].as_str()?.into(),
                            active_form: None,
                            status: match entry["status"].as_str()? {
                                "in_progress" => StepStatus::InProgress,
                                "completed" => StepStatus::Completed,
                                _ => StepStatus::Pending,
                            },
                        })
                    })
                    .collect();
                let _ = events.send(ExecutionEvent::PlanChanged(PlanChange::Replace(steps)));
            }
            _ => {}
        }
    }
    if let Some((_, text)) = reply.messages.pop() {
        let _ = events.send(ExecutionEvent::FinalAnswerText(text));
    } else if permission_declined {
        let _ = events.send(ExecutionEvent::PermissionDeclined);
    }
    Ok(())
}

/// Only this request is ever answered; "always" would save a rule in the user's project.
fn permission(provider: Provider, options: &Value, approved: bool) -> Value {
    let option = if provider == Provider::OpenCode {
        Some(if approved { "once" } else { "reject" })
    } else {
        let kind = if approved {
            "allow_once"
        } else {
            "reject_once"
        };
        options
            .as_array()
            .into_iter()
            .flatten()
            .filter(|option| option["kind"] == kind)
            .find_map(|option| option["optionId"].as_str())
    };
    match option {
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

fn approval(
    provider: Provider,
    id: &Value,
    call: &Value,
    linked: Option<LinkedChatPreview>,
) -> Interaction {
    let name = call["name"]
        .as_str()
        .or_else(|| call["title"].as_str())
        .unwrap_or("tool");
    let mut input = match &call["rawInput"] {
        Value::Object(input) => input.clone(),
        _ => Default::default(),
    };
    if let Some(path) = call["locations"][0]["path"].as_str()
        && !["command", "path", "file_path"]
            .iter()
            .any(|key| input.contains_key(*key))
    {
        input.insert("path".into(), path.into());
    }
    if input.is_empty() {
        input.insert("request".into(), call["title"].clone());
    }
    let mut presentation = if provider == Provider::Gemini {
        let raw_arguments = serde_json::to_string_pretty(&input).unwrap_or_default();
        for (native, field) in [
            ("CommandLine", "command"),
            ("commandLine", "command"),
            ("Cwd", "cwd"),
            ("WorkingDirectory", "cwd"),
            ("workingDirectory", "cwd"),
        ] {
            if let Some(value) = input.remove(native) {
                input.entry(field).or_insert(value);
            }
        }
        let tool = if call["kind"] == "execute" {
            "execCommandApproval"
        } else {
            name
        };
        let mut presentation = crate::approvals::present(tool, &Value::Object(input), false);
        presentation.raw_arguments = raw_arguments;
        presentation
    } else {
        crate::approvals::present(name, &Value::Object(input), false)
    };
    presentation.linked_chat = linked.map(Box::new);
    Interaction {
        id: id.to_string(),
        title: format!("{} needs approval", provider.label()),
        kind: InteractionKind::Approval(presentation),
        deferred: false,
    }
}

fn questions(label: &str, id: &Value, params: &Value) -> Option<(Interaction, Vec<Field>)> {
    let properties = params["requestedSchema"]["properties"].as_object()?;
    let mut asked = Vec::new();
    let mut fields = Vec::new();
    for (key, schema) in properties {
        if key
            .strip_suffix("_custom")
            .is_some_and(|base| properties.contains_key(base))
        {
            continue;
        }
        let multiple = schema["type"] == "array";
        let choices = if multiple {
            &schema["items"]["anyOf"]
        } else {
            &schema["oneOf"]
        };
        let options: Vec<(String, Value)> = choices
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|choice| {
                let value = choice.get("const")?.clone();
                let label = choice["title"].as_str().or_else(|| value.as_str())?;
                Some((label.to_owned(), value))
            })
            .collect();
        if !multiple && schema["type"] != "string" {
            return None;
        }
        asked.push(Question {
            id: key.clone(),
            prompt: schema["description"]
                .as_str()
                .or_else(|| schema["title"].as_str())
                .or_else(|| params["message"].as_str())
                .unwrap_or(key)
                .to_owned(),
            options: options.iter().map(|(label, _)| label.clone()).collect(),
            multiple,
            secret: false,
        });
        fields.push(Field {
            key: key.clone(),
            options,
            multiple,
            custom: properties.contains_key(&format!("{key}_custom")),
        });
    }
    (!asked.is_empty()).then(|| {
        let interaction = Interaction {
            id: id.to_string(),
            title: format!("A question from {label}"),
            kind: InteractionKind::Questions(asked),
            deferred: false,
        };
        (interaction, fields)
    })
}

fn answer(fields: &[Field], response: &InteractionResponse) -> Value {
    if !response.approved {
        return json!({"action": "decline"});
    }
    let mut content = serde_json::Map::new();
    for field in fields {
        let given = response.answers.get(&field.key).into_iter().flatten();
        let (mut chosen, mut typed) = (Vec::new(), Vec::new());
        for value in given {
            match field.options.iter().find(|(label, _)| label == value) {
                Some((_, native)) => chosen.push(native.clone()),
                None => typed.push(value.clone()),
            }
        }
        if !typed.is_empty() {
            if field.custom {
                content.insert(format!("{}_custom", field.key), typed.join(", ").into());
            } else {
                chosen.extend(typed.into_iter().map(Value::from));
            }
        }
        if field.multiple {
            content.insert(field.key.clone(), chosen.into());
        } else if let Some(value) = chosen.into_iter().next() {
            content.insert(field.key.clone(), value);
        }
    }
    json!({"action": "accept", "content": content})
}

/// Earlier context is for the model only, so that the message itself still starts the text the
/// CLI checks for a command.
pub(crate) async fn prompt(request: &ExecutionRequest) -> Result<Vec<Value>, ExecutionError> {
    let mut blocks = Vec::new();
    if let Some(prior) = &request.prior_context {
        blocks.push(
            json!({"type": "text", "text": prior, "annotations": {"audience": ["assistant"]}}),
        );
    }
    for image in request.attachments.iter().filter(|a| a.is_image()) {
        let bytes = tokio::fs::read(&image.path)
            .await
            .map_err(|e| ExecutionError::with_source("Could not read image", e))?;
        if bytes.len() > 10 * 1024 * 1024 {
            return Err(ExecutionError::new("Image exceeds 10 MiB"));
        }
        blocks.push(
            json!({"type": "image", "mimeType": image.mime_type, "data": STANDARD.encode(bytes)}),
        );
    }
    let mut text = match request.skills.first() {
        Some(mention) => format!(
            "/{} {}{}",
            mention.reference.name,
            &request.prompt[..mention.range.start],
            &request.prompt[mention.range.end..]
        ),
        None => request.prompt.clone(),
    };
    for file in &request.attachments {
        text.push_str(&format!(
            "\n\n[Attached file {:?}, saved at {}]",
            file.name,
            file.path.display()
        ));
    }
    for input in &request.retry_inputs {
        text.push_str("\n\n");
        text.push_str(&input.text_with_files());
    }
    blocks.push(json!({"type": "text", "text": text}));
    Ok(blocks)
}

/// The CLI runs `/name` as a skill only if this session lists that skill under the name.
pub(crate) async fn require_skill(
    acp: &mut Acp,
    skill: &SkillDescriptor,
) -> Result<(), ExecutionError> {
    // The list follows the session's reply.
    let _ = timeout(Duration::from_secs(5), async {
        while acp.commands.is_empty() {
            acp.next().await?;
        }
        Ok::<_, ExecutionError>(())
    })
    .await;
    if acp.commands.iter().any(|(name, description)| {
        *name == skill.reference.name
            && (skill.description.is_empty() || description.trim() == skill.description)
    }) {
        Ok(())
    } else {
        Err(ExecutionError::new(format!(
            "{} did not advertise the selected ${} skill. Refresh Skills or remove the selection.",
            acp.provider.label(),
            skill.reference.name
        )))
    }
}

pub(crate) async fn compact(
    acp: &mut Acp,
    session: &str,
) -> Result<CompactionOutcome, ExecutionError> {
    let label = acp.provider.label();
    timeout(INACTIVITY_LIMIT, async {
        let turn = acp
            .send(
                "session/prompt",
                json!({"sessionId": session, "prompt": [{"type": "text", "text": "/compact"}]}),
            )
            .await?;
        let mut completed = false;
        loop {
            let frame = acp.next().await?;
            if frame.get("method").is_some() {
                if let Some(id) = frame.get("id") {
                    acp.refuse(id).await?;
                }
                let update = &frame["params"]["update"];
                if frame["params"]["sessionId"] == session
                    && update["sessionUpdate"] == "compaction_update"
                    && update["_meta"]["opencode/child-session"].is_null()
                {
                    match update["status"].as_str() {
                        Some("completed") => completed = true,
                        Some("failed" | "cancelled") => {
                            return Err(ExecutionError::new(format!(
                                "{label} could not compact this session: {}",
                                update["error"]["message"]
                                    .as_str()
                                    .or_else(|| update["error"].as_str())
                                    .unwrap_or("compaction did not finish")
                            )));
                        }
                        _ => {}
                    }
                }
            } else if frame["id"] == turn {
                acp.active_prompt = None;
                if frame.get("error").is_some() {
                    return Err(acp.rpc_error(&frame));
                }
                return if completed && frame["result"]["stopReason"] == "end_turn" {
                    Ok(CompactionOutcome::Compacted)
                } else {
                    Err(ExecutionError::new(format!(
                        "{label} finished without confirming context compaction."
                    )))
                };
            }
        }
    })
    .await
    .map_err(|_| {
        ExecutionError::new(format!(
            "{label} compaction timed out. Review the session before trying again."
        ))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_shell_approval_has_a_command_and_keeps_the_native_arguments() {
        let interaction = approval(
            Provider::Gemini,
            &json!("request"),
            &json!({
                "title":"Run a command", "kind":"execute",
                "rawInput":{"CommandLine":"printf fixture", "Cwd":"/tmp/fixture"}
            }),
            None,
        );
        let InteractionKind::Approval(card) = interaction.kind else {
            panic!("expected approval")
        };
        assert_eq!(card.action, ApprovalAction::Command);
        assert!(
            card.fields
                .iter()
                .any(|field| field.label == "Command" && field.value == "printf fixture")
        );
        assert!(
            card.fields
                .iter()
                .any(|field| field.label == "Working folder" && field.value == "/tmp/fixture")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&card.raw_arguments).unwrap(),
            json!({"CommandLine":"printf fixture", "Cwd":"/tmp/fixture"})
        );
    }
}
