//! HTTP surface: checks, then one call. Changes to chats live in [`crate::control`].
use crate::{
    access::{Access, PairOutcome, SESSION_SECONDS},
    control::{self, Control},
    markdown,
    server::Peer,
    stream,
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use smaller_talk_application::{
    HistoryCursor, HistoryPage, MessagePreview, MonitorError, MonitorService, PREVIEW_CHARS,
    RemoteControl, readable_reply,
};
use smaller_talk_domain::MessageRole;
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::watch;
use uuid::Uuid;

const SESSION: &str = "__Host-st_session";
/// The port the app manages. Cookies ignore ports, so a listener on any other port names its
/// cookie after it and cannot replace the app's pairing on the same host.
const MANAGED_PORT: u16 = 8443;
const CHALLENGE: &str = "__Host-st_pair";
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
     img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

#[derive(Clone)]
pub(crate) struct App {
    pub authority: Arc<str>,
    session_cookie: Arc<str>,
    pub access: Arc<Access>,
    pub monitor: Arc<MonitorService>,
    pub control: Option<Arc<Control>>,
    pub stopping: watch::Receiver<bool>,
    pub epoch: Uuid,
    pub streams: Arc<Mutex<HashMap<Uuid, usize>>>,
    rates: Arc<Mutex<Rates>>,
}

/// One bucket per paired device, or per address before pairing.
#[derive(Default)]
struct Rates(HashMap<(Option<Uuid>, Option<IpAddr>), (f64, Instant)>);

impl Rates {
    fn allow(&mut self, key: (Option<Uuid>, Option<IpAddr>)) -> bool {
        let (burst, per_second) = if key.0.is_some() {
            (60.0, 20.0)
        } else {
            (30.0, 2.0)
        };
        if self.0.len() > 256 {
            self.0.clear();
        }
        let now = Instant::now();
        let (tokens, at) = self.0.entry(key).or_insert((burst, now));
        *tokens = (*tokens + at.elapsed().as_secs_f64() * per_second).min(burst);
        *at = now;
        let allowed = *tokens >= 1.0;
        if allowed {
            *tokens -= 1.0;
        }
        allowed
    }
}

pub(crate) fn router(
    authority: String,
    port: u16,
    access: Arc<Access>,
    monitor: Arc<MonitorService>,
    stopping: watch::Receiver<bool>,
    remote: Option<(Arc<RemoteControl>, std::path::PathBuf)>,
) -> Router {
    // Port 0 picks a new port each start, which a name must outlive.
    let session_cookie = match port {
        0 | MANAGED_PORT => SESSION.to_owned(),
        port => format!("{SESSION}_{port}"),
    };
    let app = App {
        session_cookie: session_cookie.into(),
        authority: authority.into(),
        access,
        monitor,
        control: remote.map(|(remote, dir)| Arc::new(Control::new(remote, dir))),
        stopping,
        epoch: Uuid::new_v4(),
        streams: Default::default(),
        rates: Default::default(),
    };
    let asset = |kind: &'static str, body: &'static str| {
        get(move || async move { ([(header::CONTENT_TYPE, kind)], body) })
    };
    let page = asset(
        "text/html; charset=utf-8",
        include_str!("../assets/index.html"),
    );
    Router::new()
        .route("/", page.clone())
        .route("/chats/{chat}", page)
        .route(
            "/app.js",
            asset(
                "text/javascript; charset=utf-8",
                include_str!("../assets/app.js"),
            ),
        )
        .route(
            "/app.css",
            asset("text/css; charset=utf-8", include_str!("../assets/app.css")),
        )
        .route("/api/health", get(|| async { Json(json!({"ok": true})) }))
        .route("/api/pair", post(pair))
        .route("/api/pair/status", post(pair_status))
        .route("/api/session", get(session))
        .route("/api/stream", get(stream::open))
        .route("/api/chats/{chat}/history", get(history))
        .route("/api/chats/{chat}/messages/{message}", get(message))
        .layer(DefaultBodyLimit::max(1024))
        .merge(control::router(&app))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
}

fn set_cookie(name: &str, value: &str, seconds: u64) -> [(header::HeaderName, String); 1] {
    [(
        header::SET_COOKIE,
        format!("{name}={value}; Path=/; Max-Age={seconds}; Secure; HttpOnly; SameSite=Strict"),
    )]
}

/// Name, origin and rate checks for every request; security headers on every response.
async fn guard(State(app): State<App>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let text = |name: header::HeaderName| headers.get(name).map(|v| v.to_str().unwrap_or(""));
    let host_matches = headers.get_all(header::HOST).iter().count() == 1
        && text(header::HOST).is_some_and(|host| host.eq_ignore_ascii_case(&app.authority));
    let origin = text(header::ORIGIN);
    let same_origin = origin.is_none_or(|o| o.strip_prefix("https://") == Some(&*app.authority));
    let cross_site = headers
        .get("sec-fetch-site")
        .is_some_and(|v| v.as_bytes() == b"cross-site")
        && request.uri().path().starts_with("/api/");
    let peer = request
        .extensions()
        .get::<Peer>()
        .cloned()
        .unwrap_or_default();
    let device = cookie(headers, &app.session_cookie).and_then(|token| app.access.session(token));
    let allowed = app
        .rates
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .allow((device, device.is_none().then_some(peer.address).flatten()));
    let mut response = if !host_matches {
        StatusCode::MISDIRECTED_REQUEST.into_response()
    } else if !same_origin || cross_site || (request.method() != Method::GET && origin.is_none()) {
        StatusCode::FORBIDDEN.into_response()
    } else if !allowed {
        StatusCode::TOO_MANY_REQUESTS.into_response()
    } else {
        if let Some(device) = device {
            peer.authenticate(device);
        }
        let refresh = request.uri().path() == "/api/stream" && request.method() == Method::GET;
        let token = refresh
            .then(|| cookie(headers, &app.session_cookie).map(str::to_owned))
            .flatten();
        let response = next.run(request).await;
        if let (Some(id), Some(token)) = (device, token)
            && response.status().is_success()
            && app.access.refresh(id).unwrap_or(false)
        {
            (
                set_cookie(&app.session_cookie, &token, SESSION_SECONDS),
                response,
            )
                .into_response()
        } else {
            response
        }
    };
    let headers = response.headers_mut();
    for (name, value) in [
        ("cache-control", "no-store"),
        ("content-security-policy", POLICY),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-resource-policy", "same-origin"),
        ("cross-origin-opener-policy", "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// The paired device behind a request, or 401.
pub(crate) fn authorized(app: &App, headers: &HeaderMap) -> Result<Uuid, StatusCode> {
    cookie(headers, &app.session_cookie)
        .and_then(|token| app.access.session(token))
        .ok_or(StatusCode::UNAUTHORIZED)
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

async fn pair(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    Json(input): Json<Code>,
) -> Response {
    let used = peer
        .address
        .and_then(|address| app.access.use_code(address, &input.code));
    match used {
        Some((challenge, confirmation)) => (
            set_cookie(CHALLENGE, &challenge, crate::access::PAIRING_SECONDS),
            Json(json!({"confirmation": confirmation})),
        )
            .into_response(),
        None => StatusCode::FORBIDDEN.into_response(),
    }
}

async fn pair_status(State(app): State<App>, headers: HeaderMap) -> Response {
    let challenge = cookie(&headers, CHALLENGE).unwrap_or_default();
    match app.access.claim(challenge) {
        Ok(PairOutcome::Approved(token)) => (
            set_cookie(&app.session_cookie, &token, SESSION_SECONDS),
            Json(json!({"state": "approved"})),
        )
            .into_response(),
        Ok(PairOutcome::Waiting) => Json(json!({"state": "waiting"})).into_response(),
        Ok(PairOutcome::Gone) => Json(json!({"state": "gone"})).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn session(State(app): State<App>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    let device = authorized(&app, &headers)?;
    let control = app.control.is_some() && app.access.has_control(device);
    Ok(Json(json!({"ok": true, "control": control})))
}

fn failure(error: MonitorError) -> StatusCode {
    match error {
        MonitorError::NotFound => StatusCode::NOT_FOUND,
        MonitorError::Storage(_) | MonitorError::Queue(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(crate) fn message_json(message: &MessagePreview) -> Value {
    saved_message_json(
        message.id,
        message.role,
        message.created_at_ms,
        &message.text,
        message.truncated.then_some(PREVIEW_CHARS),
    )
}

pub(crate) fn saved_message_json(
    id: Uuid,
    role: MessageRole,
    at: i64,
    text: &str,
    more: Option<usize>,
) -> Value {
    let (role, html) = match role {
        MessageRole::User => ("user", markdown::render_sent(text)),
        MessageRole::Assistant => ("assistant", markdown::render(&readable_reply(text))),
    };
    let mut value = json!({"id": id, "role": role, "at": at, "more": more, "html": html});
    if role == "user" {
        value["text"] = text.into();
    }
    value
}

pub(crate) fn older_json(page: &HistoryPage) -> Value {
    page.older
        .map_or(Value::Null, |c| json!({"at": c.created_at_ms, "id": c.id}))
}

#[derive(Deserialize)]
struct Before {
    at: i64,
    id: Uuid,
}

async fn history(
    State(app): State<App>,
    headers: HeaderMap,
    Path(chat): Path<Uuid>,
    Query(before): Query<Before>,
) -> Result<Json<Value>, StatusCode> {
    let device = authorized(&app, &headers)?;
    let cursor = HistoryCursor {
        created_at_ms: before.at,
        id: before.id,
    };
    let page = app
        .monitor
        .history(chat, Some(cursor))
        .await
        .map_err(failure)?;
    // The read may have outlasted the session.
    if !app.access.is_valid(device) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Json(json!({
        "messages": page.messages.iter().map(message_json).collect::<Vec<_>>(),
        "older": older_json(&page),
    })))
}

#[derive(Deserialize)]
struct Offset {
    offset: usize,
    #[serde(default)]
    markdown: bool,
}

async fn message(
    State(app): State<App>,
    headers: HeaderMap,
    Path((chat, message)): Path<(Uuid, Uuid)>,
    Query(from): Query<Offset>,
) -> Result<Json<Value>, StatusCode> {
    let device = authorized(&app, &headers)?;
    let (text, more) = app
        .monitor
        .message(chat, message, from.offset)
        .await
        .map_err(failure)?;
    if !app.access.is_valid(device) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let next = more.then(|| from.offset + PREVIEW_CHARS);
    let html = from.markdown.then(|| markdown::render_sent(&text));
    Ok(Json(json!({"text": text, "more": next, "html": html})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_reply_shows_the_action_and_a_sent_message_keeps_the_directive() {
        let raw = "::browser-complete{title=\"Opened the page\"}\n\nReady.";
        let html = |role| saved_message_json(Uuid::nil(), role, 0, raw, None);
        assert_eq!(
            html(MessageRole::Assistant)["html"],
            "<p><em>Opened the page</em></p>\n<p>Ready.</p>\n"
        );
        let sent = html(MessageRole::User);
        assert!(
            sent["html"]
                .as_str()
                .unwrap()
                .contains("::browser-complete")
        );
        assert_eq!(sent["text"], raw);
    }
}
