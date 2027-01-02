//! Chat control for devices the Mac owner allowed. Each handler checks its input and makes one
//! call into [`RemoteControl`]. A read-only device never gets past [`allowed`].
use crate::{
    markdown,
    routes::{App, authorized, saved_message_json},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use smaller_talk_application::{
    CardAnswer, ModelChoice, ProviderUsage, RemoteCard, RemoteChat, RemoteControl, RemoteError,
    RemoteSubmission, StartRemoteChat, phone_permission_allowed,
};
use smaller_talk_domain::{
    Attachment, ComposerCommand, InteractionKind, PermissionMode, Provider, composer_command,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};
use uuid::Uuid;

const MAX_UPLOAD: usize = 50 * 1024 * 1024;
const MAX_UPLOADS_PER_DEVICE: usize = 100;
const MAX_RECEIPTS: usize = 1000;

pub(crate) struct Control {
    pub remote: Arc<RemoteControl>,
    dir: PathBuf,
    /// Files a phone uploaded or took back from its queue, which only that phone can send.
    uploads: Mutex<HashMap<String, (Uuid, Attachment)>>,
    /// Sends already accepted, kept across restarts so a retry never sends twice, even after
    /// the message was removed. Held while a send runs.
    receipts: tokio::sync::Mutex<Vec<(Uuid, String)>>,
}

impl Control {
    pub(crate) fn new(remote: Arc<RemoteControl>, dir: PathBuf) -> Self {
        let receipts = std::fs::read(dir.join("receipts.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            remote,
            dir,
            uploads: Default::default(),
            receipts: tokio::sync::Mutex::new(receipts),
        }
    }

    fn uploads(&self) -> MutexGuard<'_, HashMap<String, (Uuid, Attachment)>> {
        self.uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn hold(&self, device: Uuid, file: Attachment) -> Value {
        let value = file_json(&file);
        self.uploads().insert(file.id.clone(), (device, file));
        value
    }

    fn held(&self, device: Uuid, ids: &[String]) -> Result<Vec<Attachment>, Problem> {
        let uploads = self.uploads();
        ids.iter()
            .map(|id| {
                uploads
                    .get(id)
                    .filter(|(owner, _)| *owner == device)
                    .map(|(_, file)| file.clone())
                    .ok_or_else(|| {
                        Problem(
                            StatusCode::CONFLICT,
                            "An attached file is no longer available. Attach it again.".into(),
                        )
                    })
            })
            .collect()
    }

    fn record(&self, receipts: &mut Vec<(Uuid, String)>, operation: Uuid, digest: String) {
        receipts.push((operation, digest));
        let extra = receipts.len().saturating_sub(MAX_RECEIPTS);
        receipts.drain(..extra);
        // The saved queue entry or message still identifies the send if this cannot be written.
        if let Ok(bytes) = serde_json::to_vec(receipts) {
            let temporary = self.dir.join("receipts.tmp");
            if std::fs::write(&temporary, bytes).is_ok() {
                let _ = std::fs::rename(temporary, self.dir.join("receipts.json"));
            }
        }
    }
}

pub(crate) struct Problem(StatusCode, String);

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<RemoteError> for Problem {
    fn from(error: RemoteError) -> Self {
        let status = match &error {
            RemoteError::Invalid(_) => StatusCode::BAD_REQUEST,
            RemoteError::Missing => StatusCode::NOT_FOUND,
            RemoteError::Conflict(_) => StatusCode::CONFLICT,
            RemoteError::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, error.to_string())
    }
}

type Reply = Result<Json<Value>, Problem>;

fn done() -> Reply {
    Ok(Json(json!({"ok": true})))
}

fn context(app: &App, headers: &HeaderMap) -> Result<(Arc<Control>, Uuid), Problem> {
    let control = app
        .control
        .clone()
        .ok_or_else(|| Problem(StatusCode::NOT_FOUND, "Chat control is unavailable.".into()))?;
    let device = authorized(app, headers)
        .map_err(|status| Problem(status, "Pair this phone again.".into()))?;
    if !app.access.has_control(device) {
        return Err(Problem(
            StatusCode::FORBIDDEN,
            "This phone is read-only. Allow chat control on your Mac.".into(),
        ));
    }
    Ok((control, device))
}

/// Refuse before a request body is read.
async fn allowed(State(app): State<App>, request: Request, next: Next) -> Response {
    match context(&app, request.headers()) {
        Ok(_) => next.run(request).await,
        Err(problem) => problem.into_response(),
    }
}

pub(crate) fn router(app: &App) -> Router<App> {
    let upload = Router::new()
        .route("/api/control/attachments", post(upload))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD));
    Router::new()
        .route("/api/control/models", get(models))
        .route(
            "/api/control/attachments/{file}/preview",
            get(upload_preview),
        )
        .route("/api/control/chats", post(start))
        .route("/api/control/chats/{chat}/messages", post(send))
        .route("/api/control/chats/{chat}/actions", post(act))
        .route("/api/control/chats/{chat}/attachments", get(files))
        .route("/api/control/chats/{chat}/attachments/{file}", get(file))
        .route("/api/control/projects", get(manage).post(projects))
        .route("/api/control/search", get(search))
        .route("/api/control/archived/{chat}", get(archived))
        .layer(DefaultBodyLimit::max(512 * 1024))
        .merge(upload)
        .route_layer(middleware::from_fn_with_state(app.clone(), allowed))
}

pub(crate) fn choice_json(choice: &ModelChoice) -> Value {
    json!({
        "provider": choice.provider.key(), "model": choice.model,
        "effort": choice.effort, "plan": choice.plan,
    })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    provider: Provider,
    model: String,
    effort: Option<String>,
    plan: bool,
    permission: Option<PermissionMode>,
}

impl From<Choice> for ModelChoice {
    fn from(c: Choice) -> Self {
        Self {
            provider: c.provider,
            model: c.model,
            effort: c.effort,
            plan: c.plan,
            permission: c.permission,
        }
    }
}

async fn models(State(app): State<App>, headers: HeaderMap) -> Reply {
    let (control, _) = context(&app, &headers)?;
    let models = control.remote.models().await?;
    Ok(Json(json!({
        "providers": models.providers.iter().map(|p| json!({
            "provider": p.provider.key(),
            "label": p.provider.label(),
            "planMode": p.provider.supports_plan_mode(),
            "models": p.models.iter().map(|m| json!({
                "id": m.id, "label": m.label, "efforts": m.efforts,
                "defaultEffort": m.default_effort, "images": m.images,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "default": models.default.as_ref().map(choice_json),
        "access": models.access_defaults.iter().map(|&(provider, configured)| json!({
            "provider": provider.key(),
            "defaultLabel": configured.label(),
            "options": provider.supported_permissions().iter().copied()
                .filter(|&mode| phone_permission_allowed(configured, mode))
                .map(|mode| json!({"id": mode, "label": mode.label(), "description": mode.description()}))
                .collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })))
}

fn digest(value: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `Some` once this operation was accepted before; a different payload under it is refused.
fn repeated(receipts: &[(Uuid, String)], operation: Uuid, digest: &str) -> Result<bool, Problem> {
    match receipts.iter().find(|(id, _)| *id == operation) {
        Some((_, seen)) if seen == digest => Ok(true),
        Some(_) => Err(Problem(
            StatusCode::CONFLICT,
            "A different message was already sent with this identity.".into(),
        )),
        None => Ok(false),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Start {
    chat: Uuid,
    operation: Uuid,
    project: Option<Uuid>,
    choice: Option<Choice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage_provider: Option<Provider>,
    text: String,
    #[serde(default)]
    attachments: Vec<String>,
}

fn submission_reply(result: RemoteSubmission) -> Reply {
    match result {
        RemoteSubmission::Submitted => done(),
        RemoteSubmission::Usage { provider, report } => {
            let report = match report {
                ProviderUsage::Report(report) => report,
                ProviderUsage::LastReported { refresh_hint } => refresh_hint.into(),
            };
            Ok(Json(
                json!({ "ok": true, "usage": { "provider": provider.key(), "label": provider.label(), "report": report } }),
            ))
        }
    }
}

async fn start(State(app): State<App>, headers: HeaderMap, Json(input): Json<Start>) -> Reply {
    let (control, device) = context(&app, &headers)?;
    let query = composer_command(&input.text) == ComposerCommand::Usage;
    // Usage has no write to deduplicate and can run while other devices submit messages.
    let receipt = if query {
        None
    } else {
        Some((control.receipts.lock().await, digest(&(device, &input))))
    };
    context(&app, &headers)?;
    if let Some((receipts, digest)) = &receipt
        && repeated(receipts, input.operation, digest)?
    {
        return done();
    }
    let attachments = control.held(device, &input.attachments)?;
    let result = control
        .remote
        .start(StartRemoteChat {
            chat_id: input.chat,
            operation: input.operation,
            project: input.project,
            choice: input.choice.map(Into::into),
            usage_provider: input.usage_provider,
            text: input.text,
            attachments,
        })
        .await?;
    if let Some((mut receipts, digest)) = receipt {
        control.record(&mut receipts, input.operation, digest);
    }
    submission_reply(result)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Send {
    operation: Uuid,
    text: String,
    #[serde(default)]
    attachments: Vec<String>,
}

async fn send(
    State(app): State<App>,
    headers: HeaderMap,
    Path(chat): Path<Uuid>,
    Json(input): Json<Send>,
) -> Reply {
    let (control, device) = context(&app, &headers)?;
    let query = composer_command(&input.text) == ComposerCommand::Usage;
    let receipt = if query {
        None
    } else {
        Some((
            control.receipts.lock().await,
            digest(&(device, chat, &input)),
        ))
    };
    context(&app, &headers)?;
    if let Some((receipts, digest)) = &receipt
        && repeated(receipts, input.operation, digest)?
    {
        return done();
    }
    let attachments = control.held(device, &input.attachments)?;
    let result = control
        .remote
        .send(chat, input.operation, input.text, attachments)
        .await?;
    if let Some((mut receipts, digest)) = receipt {
        control.record(&mut receipts, input.operation, digest);
    }
    submission_reply(result)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Rename {
        title: String,
    },
    Assign {
        project: Option<Uuid>,
    },
    Archive {
        archived: bool,
    },
    Delete,
    Model {
        choice: Choice,
    },
    Stop {
        attempt: Uuid,
    },
    Steer {
        attempt: Uuid,
        entry: Uuid,
    },
    /// Remove a waiting message and hand it back to edit.
    Edit {
        entry: Uuid,
    },
    Remove {
        entry: Uuid,
    },
    Retry {
        entry: Uuid,
    },
    Resume,
    Respond {
        token: u64,
        approved: bool,
        #[serde(default)]
        answers: BTreeMap<String, Vec<String>>,
    },
}

async fn act(
    State(app): State<App>,
    headers: HeaderMap,
    Path(chat): Path<Uuid>,
    Json(action): Json<Action>,
) -> Reply {
    let (control, device) = context(&app, &headers)?;
    let remote = &control.remote;
    match action {
        Action::Rename { title } => remote.rename_chat(chat, &title).await?,
        Action::Assign { project } => remote.assign(chat, project).await?,
        Action::Archive { archived } => remote.set_archived(chat, archived).await?,
        Action::Delete => remote.delete_chat(chat).await?,
        Action::Model { choice } => remote.set_model(chat, &choice.into()).await?,
        Action::Stop { attempt } => remote.stop(chat, attempt).await?,
        Action::Steer { attempt, entry } => remote.steer(chat, attempt, entry).await?,
        Action::Edit { entry } => {
            let draft = remote.take(chat, entry).await?;
            let files: Vec<Value> = draft
                .attachments
                .into_iter()
                .map(|file| control.hold(device, file))
                .collect();
            return Ok(Json(json!({"text": draft.text, "attachments": files})));
        }
        Action::Remove { entry } => {
            remote.take(chat, entry).await?;
        }
        Action::Retry { entry } => remote.retry(chat, entry).await?,
        Action::Resume => remote.resume(chat).await?,
        Action::Respond {
            token,
            approved,
            answers,
        } => {
            remote
                .respond(chat, token, CardAnswer { approved, answers })
                .await?
        }
    }
    done()
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum ProjectAction {
    Create {
        id: Uuid,
        name: String,
        /// Reuse the working folder of this existing project.
        folder_from: Option<Uuid>,
    },
    Rename {
        id: Uuid,
        name: String,
    },
    Remove {
        id: Uuid,
    },
}

async fn projects(
    State(app): State<App>,
    headers: HeaderMap,
    Json(action): Json<ProjectAction>,
) -> Reply {
    let (control, _) = context(&app, &headers)?;
    let remote = &control.remote;
    match action {
        ProjectAction::Create {
            id,
            name,
            folder_from,
        } => remote.create_project(id, &name, folder_from).await?,
        ProjectAction::Rename { id, name } => remote.rename_project(id, &name).await?,
        ProjectAction::Remove { id } => remote.remove_project(id).await?,
    }
    done()
}

async fn manage(State(app): State<App>, headers: HeaderMap) -> Reply {
    let (control, _) = context(&app, &headers)?;
    let value = manage_json(&control).await?;
    context(&app, &headers)?;
    Ok(Json(value))
}

#[derive(Deserialize)]
struct Text {
    q: String,
    #[serde(default)]
    hidden: String,
}

async fn search(State(app): State<App>, headers: HeaderMap, Query(input): Query<Text>) -> Reply {
    let (control, _) = context(&app, &headers)?;
    let hidden_projects = input
        .hidden
        .split_terminator(',')
        .map(Uuid::parse_str)
        .collect::<Result<_, _>>()
        .map_err(|_| Problem(StatusCode::BAD_REQUEST, "Invalid project filter.".into()))?;
    let hits = control.remote.search(&input.q, hidden_projects).await?;
    context(&app, &headers)?;
    Ok(Json(json!({"hits": hits.iter().map(|h| json!({
        "chat": h.chat_id, "title": h.title, "project": h.project,
        "message": h.message_id, "excerpt": h.excerpt,
    })).collect::<Vec<_>>()})))
}

async fn archived(State(app): State<App>, headers: HeaderMap, Path(chat): Path<Uuid>) -> Reply {
    let (control, _) = context(&app, &headers)?;
    let (chat, messages) = control.remote.archived_history(chat).await?;
    context(&app, &headers)?;
    let updated_at = messages
        .last()
        .map_or(chat.created_at, |message| message.created_at);
    Ok(Json(json!({
        "title": chat.title,
        "updatedAt": updated_at.timestamp_millis(),
        "messages": messages.iter().map(|message| saved_message_json(
            message.id, message.role, message.created_at.timestamp_millis(), &message.body, None,
        )).collect::<Vec<_>>(),
    })))
}

fn file_json(file: &Attachment) -> Value {
    json!({
        "id": file.id, "name": file.name, "size": file.byte_len, "image": file.is_image(),
    })
}

/// A file name with no path in it, which storage uses for the name and type.
fn file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = base
        .chars()
        .filter(|c| !c.is_control())
        .skip_while(|c| *c == '.')
        .collect();
    let mut start = clean.len().saturating_sub(120);
    while !clean.is_char_boundary(start) {
        start += 1;
    }
    match &clean[start..] {
        "" => "file".into(),
        kept => kept.into(),
    }
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

async fn upload(
    State(app): State<App>,
    headers: HeaderMap,
    Query(input): Query<Name>,
    body: Bytes,
) -> Reply {
    let (control, device) = context(&app, &headers)?;
    if control
        .uploads()
        .values()
        .filter(|(owner, _)| *owner == device)
        .count()
        >= MAX_UPLOADS_PER_DEVICE
    {
        return Err(Problem(
            StatusCode::CONFLICT,
            "Too many files uploaded. Turn Mobile Access off and on to clear them.".into(),
        ));
    }
    let failed = |_| {
        Problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The Mac could not save the file.".into(),
        )
    };
    let folder = control.dir.join("uploads").join(Uuid::new_v4().to_string());
    tokio::fs::create_dir_all(&folder).await.map_err(failed)?;
    let path = folder.join(file_name(&input.name));
    let written = tokio::fs::write(&path, &body).await;
    let imported = match written {
        Ok(()) => control.remote.import(path).await.map_err(Problem::from),
        Err(error) => Err(failed(error)),
    };
    let _ = tokio::fs::remove_dir_all(folder).await;
    let file = imported?;
    Ok(Json(control.hold(device, file)))
}

async fn files(State(app): State<App>, headers: HeaderMap, Path(chat): Path<Uuid>) -> Reply {
    let (control, _) = context(&app, &headers)?;
    let files = control.remote.message_attachments(chat).await?;
    Ok(Json(json!({"files": files.iter().map(|(message, file)| {
        let mut value = file_json(file);
        value["message"] = json!(message);
        value
    }).collect::<Vec<_>>()})))
}

/// Only the device that attached the file can see its draft thumbnail.
async fn upload_preview(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, Problem> {
    let (control, device) = context(&app, &headers)?;
    let missing = || {
        Problem(
            StatusCode::NOT_FOUND,
            "No attachment preview is available.".into(),
        )
    };
    let path = control
        .uploads()
        .get(&id)
        .filter(|(owner, file)| *owner == device && file.is_image())
        .and_then(|(_, file)| file.preview_path.clone())
        .ok_or_else(missing)?;
    let body = tokio::fs::read(path).await.map_err(|_| missing())?;
    context(&app, &headers)?;
    Ok(([(header::CONTENT_TYPE, "image/png")], body).into_response())
}

async fn file(
    State(app): State<App>,
    headers: HeaderMap,
    Path((chat, id)): Path<(Uuid, String)>,
) -> Result<Response, Problem> {
    let (control, _) = context(&app, &headers)?;
    let missing = || Problem(StatusCode::NOT_FOUND, "That file is not available.".into());
    let file = control
        .remote
        .message_attachments(chat)
        .await?
        .into_iter()
        .map(|(_, file)| file)
        .find(|file| file.id == id)
        .ok_or_else(missing)?;
    // Only a thumbnail or a plain image is shown; everything else is downloaded.
    let (path, kind) = match (&file.preview_path, file.mime_type.as_str()) {
        (Some(preview), _) if file.is_image() => (preview.clone(), "image/png"),
        (_, "image/png") => (file.path.clone(), "image/png"),
        (_, "image/jpeg") => (file.path.clone(), "image/jpeg"),
        _ => (file.path.clone(), "application/octet-stream"),
    };
    let body = tokio::fs::read(path).await.map_err(|_| missing())?;
    context(&app, &headers)?;
    let name: String = file
        .name
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || "-_. ".contains(c) => c,
            _ => '_',
        })
        .collect();
    let disposition = if kind.starts_with("image/") {
        "inline".to_owned()
    } else {
        format!("attachment; filename=\"{name}\"")
    };
    Ok((
        [
            (header::CONTENT_TYPE, kind.to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response())
}

fn card_json(card: &RemoteCard) -> Value {
    let mut value = json!({
        "token": card.token, "title": card.card.title, "macOnly": card.mac_only,
        "deferred": card.card.deferred,
    });
    let kind = match &card.card.kind {
        InteractionKind::Approval(p) => {
            if !card.mac_only {
                value["explanation"] = json!(p.explanation);
                value["fields"] = p
                    .fields
                    .iter()
                    .map(|f| json!({"label": f.label, "value": f.value}))
                    .collect::<Vec<_>>()
                    .into();
                value["arguments"] = json!(p.raw_arguments);
                value["allow"] = json!(p.allow_label);
                value["chatPreview"] = p.linked_chat.as_ref().map_or(Value::Null, |c| {
                    json!({
                        "title": c.title, "brief": c.brief, "tool": c.tool, "server": c.server,
                        "provider": c.provider_label, "model": c.model_label,
                    })
                });
            }
            "approval"
        }
        InteractionKind::Questions(questions) => {
            value["questions"] = questions
                .iter()
                .map(|q| {
                    if q.secret {
                        json!({"id": q.id, "prompt": "Private question", "options": []})
                    } else {
                        json!({
                            "id": q.id, "prompt": q.prompt, "options": q.options,
                            "multiple": q.multiple,
                        })
                    }
                })
                .collect::<Vec<_>>()
                .into();
            "questions"
        }
        InteractionKind::LeavePlan { detail } => {
            if !card.mac_only {
                value["html"] = markdown::render(detail).into();
            }
            "plan"
        }
        InteractionKind::OpenLink(_) => "link",
        InteractionKind::Form(_) => "form",
    };
    value["kind"] = kind.into();
    value
}

pub(crate) fn chat_json(chat: &RemoteChat) -> Value {
    json!({
        "project": chat.project,
        "choice": choice_json(&chat.choice),
        "permission": chat.permission.label(),
        "attempt": chat.run.attempt,
        "busy": chat.run.busy(),
        "stopping": chat.run.stopping,
        "steer": chat.run.steer_available,
        "paused": chat.paused,
        "queue": chat.queue.iter().map(|q| json!({
            "id": q.id, "text": q.text, "files": q.files, "state": q.state, "error": q.error,
        })).collect::<Vec<_>>(),
        "cards": chat.cards.iter().map(card_json).collect::<Vec<_>>(),
    })
}

/// Projects and archived chats, which the read-only list leaves out.
pub(crate) async fn manage_json(control: &Control) -> Result<Value, RemoteError> {
    let projects = control.remote.projects().await?;
    let archived = control.remote.archived().await?;
    Ok(json!({
        "projects": projects.iter().map(|p| json!({
            "id": p.id, "name": p.name,
            "folder": p.folder.as_ref().and_then(|f| f.file_name()).and_then(|n| n.to_str()),
        })).collect::<Vec<_>>(),
        "archived": archived.iter().map(|c| json!({
            "id": c.id, "title": c.title, "project": c.project,
        })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn uploaded_names_never_carry_a_path() {
        assert_eq!(file_name("../../etc/passwd"), "passwd");
        assert_eq!(file_name("a\\b\\photo.JPG"), "photo.JPG");
        assert_eq!(file_name("../.."), "file");
        assert_eq!(file_name(".env"), "env");
        assert_eq!(file_name(""), "file");
        assert!(file_name(&format!("{}.txt", "é".repeat(200))).len() <= 120);
    }
}
