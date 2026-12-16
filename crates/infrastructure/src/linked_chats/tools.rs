//! The MCP methods and the tools. The descriptions carry all the guidance the agent gets: no
//! instruction text is added, so turning a setting on starts no new provider sessions.
use serde_json::{Value, json};
use smaller_talk_application::{
    LinkedChatError, LinkedChatService, NewScheduleInput, ScheduleChanges, ScheduleListing,
    ScheduleToolAccess, ScheduleToolService, StartLinkedChatInput,
};
use smaller_talk_domain::{Cadence, Provider, READ_ANSWER_BYTES, Schedule, WEEKDAY_NAMES};
use std::sync::Arc;
use uuid::Uuid;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// The services behind the tools, once the app has attached them.
pub(super) struct Services {
    pub links: Option<Arc<LinkedChatService>>,
    pub schedules: Option<Arc<ScheduleToolService>>,
}

const SCHEDULE_TOOLS: [&str; 6] = [
    "list_schedules",
    "create_schedule",
    "update_schedule",
    "set_schedule_enabled",
    "delete_schedule",
    "run_schedule_now",
];

/// The reply to one JSON-RPC message, or `None` for a notification or a response.
pub(super) async fn answer(services: &Services, caller: Uuid, message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message.get("method")?.as_str().unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => list(services, caller)
            .await
            .map(|tools| json!({ "tools": tools }))
            .map_err(|error| (-32603, error)),
        "tools/call" => Ok(call(services, caller, &params).await),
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
            "title": "Smaller Talk",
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

fn ask_definition() -> Value {
    json!({
        "name": "ask_chat",
        "description": "Ask one of the user's existing chats a question, when the user names that chat. Write the question so it stands on its own: that chat cannot see this conversation. The user checks the destination and wording first, so the call can take minutes. Then end your turn: the chat's answer arrives here as a new message, for you to explain to the user.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "The chat's exact title, as the user gave it." },
                "question": { "type": "string", "description": "The question, complete on its own." }
            },
            "required": ["title", "question"],
            "additionalProperties": false
        }
    })
}

/// The tools the caller is offered now, by setting and by what kind of chat it is.
async fn list(services: &Services, caller: Uuid) -> Result<Vec<Value>, String> {
    let mut tools = Vec::new();
    if let Some(links) = &services.links
        && links.offered().await.map_err(|e| e.to_string())?
    {
        let child = links
            .starts_no_chats(caller)
            .await
            .map_err(|e| e.to_string())?;
        tools.extend(definitions(child));
        if !links
            .is_scheduled_run(caller)
            .await
            .map_err(|e| e.to_string())?
        {
            tools.push(ask_definition());
        }
    }
    if let Some(schedules) = &services.schedules {
        match schedules.access(caller).await.map_err(|e| e.to_string())? {
            ScheduleToolAccess::None => {}
            ScheduleToolAccess::ReadOnly => tools.extend(schedule_definitions(false)),
            ScheduleToolAccess::All => tools.extend(schedule_definitions(true)),
        }
    }
    Ok(tools)
}

pub(super) fn schedule_definitions(changes: bool) -> Vec<Value> {
    let schedule_id = json!({
        "type": "string",
        "description": "The id of a schedule, from list_schedules or create_schedule."
    });
    let repeat = json!({
        "type": "object",
        "description": "When it runs, in the user's local time. One of four presets; there is no cron syntax.",
        "properties": {
            "kind": {
                "type": "string",
                "enum": ["every_hours", "daily", "weekdays", "weekly"],
                "description": "every_hours: at a minute past every Nth hour, counted from midnight. weekdays: Monday to Friday. weekly: once a week on one day."
            },
            "time": { "type": "string", "description": "HH:MM, 24-hour. Required for daily, weekdays and weekly." },
            "day": {
                "type": "string",
                "enum": ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"],
                "description": "Required for weekly."
            },
            "hours": { "type": "integer", "minimum": 1, "maximum": 24, "description": "Required for every_hours: hours between runs." },
            "minute": { "type": "integer", "minimum": 0, "maximum": 59, "description": "For every_hours: the minute past the hour. Defaults to 0." }
        },
        "required": ["kind"],
        "additionalProperties": false
    });
    let fields = |required: &[&str]| {
        json!({
            "type": "object",
            "properties": {
                "schedule_id": schedule_id,
                "title": { "type": "string", "description": "A short name. Each run's chat is titled with it and the date and time." },
                "prompt": { "type": "string", "description": "The first message of every run. Its agent cannot see this conversation, so say everything it needs." },
                "repeat": repeat,
                "provider": { "type": "string", "enum": ["claude", "codex"] },
                "model": { "type": "string", "description": "A model id the provider offers." },
                "effort": { "type": "string", "description": "A reasoning effort the model supports." },
                "keep_runs": { "type": "integer", "minimum": 1, "description": "How many of the latest run chats to keep. Older ones are deleted unless the user wrote in them." },
                "deadline_minutes": { "type": "integer", "minimum": 1, "description": "How long a run may take before it is stopped." }
            },
            "required": required,
            "additionalProperties": false
        })
    };
    let mut create = fields(&["title", "prompt", "repeat"]);
    create["properties"]
        .as_object_mut()
        .expect("an object")
        .remove("schedule_id");
    let id_only = json!({
        "type": "object",
        "properties": { "schedule_id": schedule_id },
        "required": ["schedule_id"],
        "additionalProperties": false
    });
    let asks = "The user is asked to approve it in this chat first, so the call can take minutes; it says whether they approved.";
    let mut tools = vec![json!({
        "name": "list_schedules",
        "description": "List the user's scheduled tasks: saved prompts Smaller Talk runs as new chats on a cadence while the app is open. Each has its id, title, prompt, repeat, whether it is on, its next run, folder, model, permissions and its last run's outcome.",
        "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        "annotations": { "readOnlyHint": true }
    })];
    if changes {
        tools.extend([
            json!({
                "name": "create_schedule",
                "description": format!("Save a prompt that Smaller Talk runs as a new chat on a cadence, in local time, while the app is open. Missed runs are not caught up. Runs work in this chat's folder with this chat's permission mode; provider, model and effort default to this chat's. The schedule starts on. {asks}"),
                "inputSchema": create
            }),
            json!({
                "name": "update_schedule",
                "description": format!("Change a schedule. Give only what changes; the rest is kept. {asks}"),
                "inputSchema": fields(&["schedule_id"])
            }),
            json!({
                "name": "set_schedule_enabled",
                "description": format!("Turn a schedule on or off. An off schedule keeps its settings and does not run. {asks}"),
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "schedule_id": schedule_id,
                        "enabled": { "type": "boolean" }
                    },
                    "required": ["schedule_id", "enabled"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "delete_schedule",
                "description": format!("Delete a schedule and its run history. The chats its runs made are kept. {asks}"),
                "inputSchema": id_only.clone(),
                "annotations": { "destructiveHint": true }
            }),
            json!({
                "name": "run_schedule_now",
                "description": format!("Start a run of a schedule now, as a new chat, outside its cadence. Its next timed run is unchanged. {asks}"),
                "inputSchema": id_only
            }),
        ]);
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

fn number(arguments: &Value, key: &str) -> Result<Option<u32>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("{key} must be a whole number.")),
    }
}

fn provider(arguments: &Value) -> Result<Option<Provider>, String> {
    match string(arguments, "provider")?.as_deref() {
        None => Ok(None),
        Some("claude") => Ok(Some(Provider::Claude)),
        Some("codex") => Ok(Some(Provider::Codex)),
        Some(other) => Err(format!("Unknown provider {other:?}: use claude or codex.")),
    }
}

fn schedule_id(arguments: &Value) -> Result<Uuid, String> {
    let value = required(arguments, "schedule_id")?;
    Uuid::parse_str(value.trim()).map_err(|_| format!("{value:?} is not a schedule id."))
}

/// A `repeat` object as a cadence. Values out of range are left for the cadence's own check.
pub(super) fn cadence(repeat: &Value) -> Result<Cadence, String> {
    if !repeat.is_object() {
        return Err("repeat must be an object with a kind.".into());
    }
    let small = |key: &str| -> Result<Option<u8>, String> {
        number(repeat, key)?
            .map(|n| u8::try_from(n).map_err(|_| format!("{key} is out of range.")))
            .transpose()
    };
    let time = || -> Result<(u8, u8), String> {
        let value = required(repeat, "time")?;
        value
            .trim()
            .split_once(':')
            .and_then(|(h, m)| Some((h.parse().ok()?, m.parse().ok()?)))
            .ok_or_else(|| format!("time {value:?} is not HH:MM."))
    };
    match required(repeat, "kind")?.as_str() {
        "every_hours" => Ok(Cadence::EveryHours {
            hours: small("hours")?.ok_or("hours is required for every_hours.")?,
            minute: small("minute")?.unwrap_or(0),
        }),
        "daily" => time().map(|(hour, minute)| Cadence::Daily { hour, minute }),
        "weekdays" => time().map(|(hour, minute)| Cadence::Weekdays { hour, minute }),
        "weekly" => {
            let day = required(repeat, "day")?;
            let weekday = WEEKDAY_NAMES
                .iter()
                .position(|name| name.eq_ignore_ascii_case(day.trim()))
                .ok_or_else(|| format!("day {day:?} is not a day of the week."))?;
            let (hour, minute) = time()?;
            Ok(Cadence::Weekly {
                weekday: weekday as u8,
                hour,
                minute,
            })
        }
        other => Err(format!(
            "Unknown repeat kind {other:?}: use every_hours, daily, weekdays or weekly."
        )),
    }
}

/// A cadence in the same form `repeat` takes, so the agent can send it back changed.
fn repeat_json(cadence: &Cadence) -> Value {
    let time = |hour: u8, minute: u8| format!("{hour:02}:{minute:02}");
    match *cadence {
        Cadence::EveryHours { hours, minute } => {
            json!({ "kind": "every_hours", "hours": hours, "minute": minute })
        }
        Cadence::Daily { hour, minute } => json!({ "kind": "daily", "time": time(hour, minute) }),
        Cadence::Weekdays { hour, minute } => {
            json!({ "kind": "weekdays", "time": time(hour, minute) })
        }
        Cadence::Weekly {
            weekday,
            hour,
            minute,
        } => json!({
            "kind": "weekly",
            "day": WEEKDAY_NAMES[usize::from(weekday.min(6))].to_lowercase(),
            "time": time(hour, minute)
        }),
    }
}

fn listing(entry: ScheduleListing) -> Value {
    let schedule = &entry.summary.schedule;
    json!({
        "schedule_id": schedule.id,
        "title": schedule.title,
        "enabled": schedule.enabled,
        "repeat": repeat_json(&schedule.cadence),
        "repeat_label": schedule.cadence.label(),
        "next_run": entry.next_due,
        "running": entry.summary.busy,
        "last_run": entry.summary.last_run.as_ref().map(|run| json!({
            "outcome": run.outcome.map_or("running", |o| o.key()),
            "detail": run.detail,
            "chat_id": run.chat_id,
        })),
        "folder": entry.folder,
        "provider": schedule.execution.provider.key(),
        "model": schedule.execution.model,
        "effort": schedule.execution.effort,
        "permissions": schedule.execution.permission_mode().label(),
        "keep_runs": schedule.keep_runs,
        "deadline_minutes": schedule.deadline_minutes,
        "prompt": schedule.prompt,
    })
}

fn described(schedule: &Schedule) -> String {
    format!(
        "\"{}\" ({}), {}",
        schedule.title,
        schedule.id,
        schedule.cadence.label().to_lowercase()
    )
}

async fn run_schedule_tool(
    service: &ScheduleToolService,
    caller: Uuid,
    name: &str,
    arguments: &Value,
) -> Result<String, String> {
    let failed = |error: smaller_talk_application::ScheduleToolError| error.to_string();
    match name {
        "list_schedules" => {
            let schedules = service.list().await.map_err(failed)?;
            if schedules.is_empty() {
                return Ok("There are no schedules.".into());
            }
            let schedules: Vec<Value> = schedules.into_iter().map(listing).collect();
            Ok(serde_json::to_string_pretty(&schedules).unwrap_or_default())
        }
        "create_schedule" => {
            let schedule = service
                .create(
                    caller,
                    NewScheduleInput {
                        title: required(arguments, "title")?,
                        prompt: required(arguments, "prompt")?,
                        cadence: cadence(&arguments["repeat"])?,
                        provider: provider(arguments)?,
                        model: string(arguments, "model")?,
                        effort: string(arguments, "effort")?,
                        keep_runs: number(arguments, "keep_runs")?,
                        deadline_minutes: number(arguments, "deadline_minutes")?,
                    },
                )
                .await
                .map_err(failed)?;
            Ok(format!(
                "The user approved. Created schedule {}. It is on.",
                described(&schedule)
            ))
        }
        "update_schedule" => {
            let repeat = &arguments["repeat"];
            let schedule = service
                .update(
                    caller,
                    schedule_id(arguments)?,
                    ScheduleChanges {
                        title: string(arguments, "title")?,
                        prompt: string(arguments, "prompt")?,
                        cadence: (!repeat.is_null()).then(|| cadence(repeat)).transpose()?,
                        provider: provider(arguments)?,
                        model: string(arguments, "model")?,
                        effort: string(arguments, "effort")?,
                        keep_runs: number(arguments, "keep_runs")?,
                        deadline_minutes: number(arguments, "deadline_minutes")?,
                    },
                )
                .await
                .map_err(failed)?;
            Ok(format!(
                "The user approved. Saved schedule {}.",
                described(&schedule)
            ))
        }
        "set_schedule_enabled" => {
            let enabled = arguments["enabled"]
                .as_bool()
                .ok_or("enabled must be true or false.")?;
            let schedule = service
                .set_enabled(caller, schedule_id(arguments)?, enabled)
                .await
                .map_err(failed)?;
            Ok(format!(
                "The user approved. Schedule {} is {}.",
                described(&schedule),
                if enabled { "on" } else { "off" }
            ))
        }
        "delete_schedule" => {
            let schedule = service
                .delete(caller, schedule_id(arguments)?)
                .await
                .map_err(failed)?;
            Ok(format!(
                "The user approved. Deleted schedule \"{}\"; its chats are kept.",
                schedule.title
            ))
        }
        "run_schedule_now" => {
            let schedule = service
                .run_now(caller, schedule_id(arguments)?)
                .await
                .map_err(failed)?;
            Ok(format!(
                "The user approved. A run of \"{}\" has started as a new chat. You are not told when it finishes.",
                schedule.title
            ))
        }
        other => Err(format!("Unknown tool {other:?}.")),
    }
}

async fn call(services: &Services, caller: Uuid, params: &Value) -> Value {
    let name = params["name"].as_str().unwrap_or_default();
    let arguments = &params["arguments"];
    let result = if SCHEDULE_TOOLS.contains(&name) {
        match &services.schedules {
            Some(service) => run_schedule_tool(service, caller, name, arguments).await,
            None => Err("The schedule tools are unavailable.".to_owned()),
        }
    } else {
        match &services.links {
            Some(service) => run(service, caller, name, arguments).await,
            None => Err("The linked-chat tools are unavailable.".to_owned()),
        }
    };
    match result {
        Ok(reply) => text(reply, false),
        Err(reply) => text(reply, true),
    }
}

async fn run(
    service: &Arc<LinkedChatService>,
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
        "ask_chat" => {
            let title = service
                .ask_chat(
                    caller,
                    &required(arguments, "title")?,
                    &required(arguments, "question")?,
                )
                .await
                .map_err(failed)?;
            Ok(format!(
                "A card asking the user to send your question to chat \"{title}\" is now shown. It stays until they answer, which may be much later. Do not say the question was sent: it is sent only if they approve, and then the answer arrives here as a new message. Tell the user it is waiting for their approval, end your turn, and do not wait or poll."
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
