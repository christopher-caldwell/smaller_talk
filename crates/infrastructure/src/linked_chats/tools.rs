//! The MCP methods and the four tools. The descriptions carry all the guidance the agent gets:
//! no instruction text is added, so turning the setting on starts no new provider sessions.
use serde_json::{Value, json};
use smaller_talk_application::{LinkedChatError, LinkedChatService, StartLinkedChatInput};
use smaller_talk_domain::{Provider, READ_ANSWER_BYTES};
use std::sync::Arc;
use uuid::Uuid;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// The reply to one JSON-RPC message, or `None` for a notification or a response.
pub(super) async fn answer(
    service: Option<&Arc<LinkedChatService>>,
    caller: Uuid,
    message: &Value,
) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message.get("method")?.as_str().unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => match service {
            Some(service) => match service.starts_no_chats(caller).await {
                Ok(child) => Ok(json!({ "tools": definitions(child) })),
                Err(error) => Err((-32603, error.to_string())),
            },
            None => Err((-32603, "The linked-chat tools are unavailable.".to_owned())),
        },
        "tools/call" => match service {
            Some(service) => Ok(call(service, caller, &params).await),
            None => Err((-32603, "The linked-chat tools are unavailable.".to_owned())),
        },
        _ => Err((-32601, format!("Method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

fn initialize(params: &Value) -> Value {
    let requested = params["protocolVersion"].as_str().unwrap_or_default();
    let version = PROTOCOL_VERSIONS
        .into_iter()
        .find(|v| *v == requested)
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": {
            "name": "smaller-talk",
            "title": "Smaller Talk linked chats",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

pub(super) fn definitions(child: bool) -> Vec<Value> {
    let chat_id = json!({
        "type": "string",
        "description": "The id of a linked chat, from start_chat, list_linked_chats or a note."
    });
    let mut tools = vec![
        json!({
            "name": "send_message",
            "description": "Send a message to a linked chat: the chat that started this one, or a chat this one started. It is queued and becomes that chat's next message; this call does not wait for a reply. Messaging a chat you started wakes you again when it finishes that turn.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "chat_id": chat_id,
                    "message": { "type": "string", "description": "The message, complete on its own." }
                },
                "required": ["chat_id", "message"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_linked_chats",
            "description": "List this chat's linked chats (the chat that started it, and the chats it started) with each one's id, title, provider and state: running, waiting for the user, idle, stopped, failed, paused or archived.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "read_linked_chat",
            "description": format!("Read the last answer of a linked chat in full, up to {} KiB. Use it after a note says the chat finished a turn: the note quotes only the start.", READ_ANSWER_BYTES / 1024),
            "inputSchema": {
                "type": "object",
                "properties": { "chat_id": chat_id },
                "required": ["chat_id"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true }
        }),
    ];
    if !child {
        tools.insert(
            0,
            json!({
                "name": "start_chat",
                "description": "Start a separate chat, with its own agent, for a self-contained piece of work in this chat's project folder. The user can open, steer or stop it. Its agent cannot see this conversation, so the brief must say everything it needs. The call returns at once: then end your turn. Do not poll or wait; you are woken with a short note each time that chat finishes a turn you asked for.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "brief": { "type": "string", "description": "The new chat's first message: the task, its context and what done looks like." },
                        "title": { "type": "string", "description": "A short title for the new chat." },
                        "provider": { "type": "string", "enum": ["claude", "codex"], "description": "Optional. Defaults to this chat's provider." },
                        "model": { "type": "string", "description": "Optional model id. Defaults to this chat's model for the same provider." },
                        "effort": { "type": "string", "description": "Optional reasoning effort the model supports." }
                    },
                    "required": ["brief", "title"],
                    "additionalProperties": false
                }
            }),
        );
    }
    tools
}

fn text(text: impl Into<String>, error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text.into() }], "isError": error })
}

fn string(arguments: &Value, key: &str) -> Result<Option<String>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::String(value) => Ok(Some(value.clone())),
        _ => Err(format!("{key} must be a string.")),
    }
}

fn required(arguments: &Value, key: &str) -> Result<String, String> {
    string(arguments, key)?.ok_or_else(|| format!("{key} is required."))
}

fn chat_id(arguments: &Value) -> Result<Uuid, String> {
    let value = required(arguments, "chat_id")?;
    Uuid::parse_str(value.trim()).map_err(|_| format!("{value:?} is not a chat id."))
}

async fn call(service: &LinkedChatService, caller: Uuid, params: &Value) -> Value {
    let name = params["name"].as_str().unwrap_or_default();
    let arguments = &params["arguments"];
    match run(service, caller, name, arguments).await {
        Ok(reply) => text(reply, false),
        Err(reply) => text(reply, true),
    }
}

async fn run(
    service: &LinkedChatService,
    caller: Uuid,
    name: &str,
    arguments: &Value,
) -> Result<String, String> {
    let failed = |error: LinkedChatError| error.to_string();
    match name {
        "start_chat" => {
            let provider = match string(arguments, "provider")?.as_deref() {
                None => None,
                Some("claude") => Some(Provider::Claude),
                Some("codex") => Some(Provider::Codex),
                Some(other) => {
                    return Err(format!("Unknown provider {other:?}: use claude or codex."));
                }
            };
            let started = service
                .start_chat(
                    caller,
                    StartLinkedChatInput {
                        brief: required(arguments, "brief")?,
                        title: required(arguments, "title")?,
                        provider,
                        model: string(arguments, "model")?,
                        effort: string(arguments, "effort")?,
                    },
                )
                .await
                .map_err(failed)?;
            Ok(format!(
                "Started chat \"{}\" ({}) with {}. It is working now. End your turn: you will be woken with a short note when it finishes a turn. Do not poll it.",
                started.chat.title,
                started.chat.id,
                started.preferences.execution.provider.label()
            ))
        }
        "send_message" => {
            let target = chat_id(arguments)?;
            service
                .send_message(caller, target, &required(arguments, "message")?)
                .await
                .map_err(failed)?;
            Ok(format!("Queued for chat {target}."))
        }
        "list_linked_chats" => {
            let chats = service.list(caller).await.map_err(failed)?;
            if chats.is_empty() {
                return Ok("This chat has no linked chats.".into());
            }
            let chats: Vec<Value> = chats
                .into_iter()
                .map(|chat| {
                    json!({
                        "chat_id": chat.id,
                        "title": chat.title,
                        "relation": chat.relation.label(),
                        "state": chat.state.label(),
                        "provider": chat.provider.key(),
                    })
                })
                .collect();
            Ok(serde_json::to_string_pretty(&chats).unwrap_or_default())
        }
        "read_linked_chat" => {
            let answer = service
                .read(caller, chat_id(arguments)?)
                .await
                .map_err(failed)?;
            let header = format!(
                "Chat \"{}\" ({}), {}.",
                answer.title,
                answer.id,
                answer.state.label()
            );
            Ok(match answer.text {
                None => format!("{header} It has not answered yet."),
                Some(text) if answer.truncated => format!(
                    "{header} Its last answer, cut at {} KiB:\n\n{text}",
                    READ_ANSWER_BYTES / 1024
                ),
                Some(text) => format!("{header} Its last answer:\n\n{text}"),
            })
        }
        other => Err(format!("Unknown tool {other:?}.")),
    }
}
