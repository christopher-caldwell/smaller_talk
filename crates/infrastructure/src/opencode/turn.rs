//! A turn's updates and requests, translated into the application's events.
use super::acp::{Acp, rpc_error};
use serde_json::{Value, json};
use smaller_talk_application::{ExecutionError, ExecutionEvent, ExecutionRequest};
use smaller_talk_domain::*;
use std::{collections::VecDeque, time::Duration};
use tokio::{sync::mpsc, time::Instant};

const INACTIVITY_LIMIT: Duration = Duration::from_secs(600);

enum Pending {
    Permission,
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
pub(super) async fn run(
    acp: &mut Acp,
    session: &str,
    prompt: Vec<Value>,
    request: &ExecutionRequest,
    events: &mpsc::UnboundedSender<ExecutionEvent>,
    mut responses: mpsc::UnboundedReceiver<InteractionResponse>,
) -> Result<(), ExecutionError> {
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
    let _ = events.send(ExecutionEvent::Activity(Activity::Working));
    let mut reply = Reply::default();
    let mut waiting: VecDeque<(Interaction, Value, Pending)> = VecDeque::new();
    let mut last_progress = Instant::now();
    loop {
        let frame = tokio::select! {
            frame = acp.next() => frame?,
            response = responses.recv(), if !waiting.is_empty() => {
                let response = response.ok_or_else(|| {
                    ExecutionError::new("The chat closed while OpenCode was waiting for an answer")
                })?;
                if waiting.front().is_some_and(|(i, _, _)| i.id == response.id) {
                    let (interaction, id, pending) = waiting.pop_front().expect("matched");
                    let result = match pending {
                        Pending::Permission => permission(response.approved),
                        Pending::Questions(fields) => answer(&fields, &response),
                    };
                    acp.respond(&id, result).await?;
                    if let Some(answered) = interaction.answered_questions(&response) {
                        let _ = events.send(ExecutionEvent::QuestionAnswered(answered));
                    }
                    crate::approvals::show_interaction(events, waiting.front().map(|w| &w.0))?;
                    last_progress = Instant::now();
                }
                continue;
            }
            _ = tokio::time::sleep_until(last_progress + INACTIVITY_LIMIT), if waiting.is_empty() => {
                return Err(ExecutionError::new("OpenCode stopped sending progress for 10 minutes. Review any partial response before retrying."));
            }
        };
        last_progress = Instant::now();
        let Some(method) = frame["method"].as_str() else {
            if frame["id"] != turn {
                continue;
            }
            if frame.get("error").is_some() {
                return Err(rpc_error(&frame));
            }
            match frame["result"]["stopReason"].as_str() {
                Some("end_turn") => break,
                reason => {
                    return Err(ExecutionError::new(format!(
                        "OpenCode ended the turn early ({}).",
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
                        call["name"].as_str()?.strip_prefix(&format!("{server}_"))
                    });
                    let allowed = request.settings.permission_mode() == PermissionMode::FullAccess
                        || tool.is_some_and(|tool| {
                            crate::linked_chats::auto_approves(tool, &request.settings)
                        });
                    if allowed {
                        acp.respond(id, permission(true)).await?;
                        continue;
                    }
                    let linked = server.as_deref().zip(tool).and_then(|(server, tool)| {
                        crate::linked_chats::start_chat_preview(server, tool, &call["rawInput"])
                    });
                    (approval(id, call, linked), Pending::Permission)
                }
                "elicitation/create" => match questions(id, params) {
                    Some((interaction, fields)) => (interaction, Pending::Questions(fields)),
                    None => {
                        acp.respond(id, json!({"action": "cancel"})).await?;
                        let _ = events.send(ExecutionEvent::Notice(
                            "OpenCode asked for something Smaller Talk cannot show.".into(),
                        ));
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
    }
    Ok(())
}

/// Only this request is ever answered; "always" would save a rule in the user's project.
fn permission(approved: bool) -> Value {
    let option = if approved { "once" } else { "reject" };
    json!({"outcome": {"outcome": "selected", "optionId": option}})
}

fn approval(id: &Value, call: &Value, linked: Option<LinkedChatPreview>) -> Interaction {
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
    let mut presentation = crate::approvals::present(name, &Value::Object(input), false);
    presentation.linked_chat = linked.map(Box::new);
    Interaction {
        id: id.to_string(),
        title: "OpenCode needs approval".into(),
        kind: InteractionKind::Approval(presentation),
        deferred: false,
    }
}

fn questions(id: &Value, params: &Value) -> Option<(Interaction, Vec<Field>)> {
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
            title: "A question from OpenCode".into(),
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
