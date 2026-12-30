//! Local panels: programs the user installed that serve one page on this machine, opened on
//! request beside a chat. See `docs/local-panel.md`.
//!
//! The host knows nothing about what a panel is for. It reads manifests the user placed in the
//! data folder, starts one program when asked, tells it the bound project folder and then trusts
//! only that program's stdout, as validated lines. The program's page gets no host privileges.
//!
//! Host to program, one JSON line each, then stdin stays open until the panel closes:
//! `{"type":"open","protocol":1,"project":"/absolute/project/folder"}`
//!
//! Program to host:
//! `{"type":"ready","url":"http://127.0.0.1:PORT/"}` once,
//! `{"type":"draft","text":"..."}` only after the user asked the panel to add text to the draft,
//! `{"type":"error","text":"short message"}`.
use crate::extension::wire::{self, Line};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::Command,
    sync::watch,
    task::JoinHandle,
    time::Instant,
};

const PROTOCOL: u32 = 1;
/// Longest draft a panel may add, in UTF-8 bytes.
const MAX_DRAFT_BYTES: usize = 8192;
const MAX_ERROR_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 80;
/// Manifests read from the panels folder; more are ignored.
const MAX_PANELS: usize = 32;
/// Invalid lines tolerated before the panel is closed.
const MAX_INVALID_LINES: u32 = 20;
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a panel gets to exit after its stdin closes before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);
const PANEL_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin";

/// What the user wrote in `panels/<id>.json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PanelManifest {
    pub id: String,
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub include_chat_id: bool,
    pub icon: PanelIcon,
}

/// The built-in artwork a manifest may ask for by name. A manifest never supplies a file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PanelIcon {
    #[default]
    Generic,
    Cube,
}

impl PanelManifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| format!("not valid JSON: {error}"))?;
        let object = value.as_object().ok_or("expected a JSON object")?;
        if let Some(unknown) = object.keys().find(|key| {
            !["id", "name", "command", "args", "include_chat_id", "icon"].contains(&key.as_str())
        }) {
            return Err(format!("unknown field {unknown:?}"));
        }
        let text = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{key:?} must be a string"))
        };
        let id = text("id")?;
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err("\"id\" must be 1 to 64 letters, digits, '.', '_' or '-'".into());
        }
        let name = text("name")?;
        if name.trim().is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
        {
            return Err(format!(
                "\"name\" must be 1 to {MAX_NAME_CHARS} characters on one line"
            ));
        }
        let command = PathBuf::from(text("command")?);
        if !command.is_absolute() {
            return Err("\"command\" must be an absolute path".into());
        }
        let args = match object.get("args") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or("\"args\" must be strings")
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err("\"args\" must be a list of strings".into()),
        };
        Ok(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            command,
            args,
            include_chat_id: match object.get("include_chat_id") {
                None => false,
                Some(Value::Bool(value)) => *value,
                _ => return Err("include_chat_id must be a boolean".into()),
            },
            // A name from a newer app falls back rather than hiding the panel.
            icon: match object.get("icon") {
                None => PanelIcon::Generic,
                Some(Value::String(name)) if name == "cube" => PanelIcon::Cube,
                Some(Value::String(_)) => PanelIcon::Generic,
                Some(_) => return Err("\"icon\" must be a string".into()),
            },
        })
    }
}

/// The valid manifests in `folder` ordered by id, and a line for each file that was skipped.
/// A missing folder means no panels. Nothing is started.
pub fn discover_panels(folder: &Path) -> (Vec<PanelManifest>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return (Vec::new(), Vec::new());
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json") && path.is_file())
        .collect();
    paths.sort();
    let (mut panels, mut problems) = (Vec::new(), Vec::new());
    for path in paths {
        if panels.len() >= MAX_PANELS {
            problems.push(format!("{}: more than {MAX_PANELS} panels", path.display()));
            continue;
        }
        let parsed = std::fs::read_to_string(&path)
            .map_err(|error| format!("could not read it: {error}"))
            .and_then(|text| PanelManifest::parse(&text))
            .and_then(|panel| {
                let stem = path.file_stem().and_then(|s| s.to_str());
                if stem == Some(panel.id.as_str()) {
                    Ok(panel)
                } else {
                    Err("the file name must be the panel id plus .json".into())
                }
            });
        match parsed {
            Ok(panel) => panels.push(panel),
            Err(why) => problems.push(format!("{}: {why}", path.display())),
        }
    }
    (panels, problems)
}

/// `url` only if it is exactly `http://127.0.0.1:PORT/`: the literal IPv4 loopback address, an
/// explicit port and the root path, with nothing else.
pub fn loopback_url(url: &str) -> Option<String> {
    let digits = url.strip_prefix("http://127.0.0.1:")?.strip_suffix('/')?;
    if digits.is_empty()
        || digits.len() > 5
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let port: u16 = digits.parse().ok()?;
    Some(format!("http://127.0.0.1:{port}/"))
}

/// What a running panel reported. Each is already validated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PanelEvent {
    /// The page to show.
    Ready(String),
    WorkspaceReady(String),
    OpenThread {
        focus: Option<u64>,
        thread: String,
        request: Option<String>,
    },
    /// Text the user asked the panel to add to the draft.
    Draft(String),
    /// A titled snapshot to keep separate from editable text until send.
    Context {
        title: String,
        text: String,
        focus: Option<u64>,
        prompt: Option<String>,
    },
    /// A short message to show with the panel.
    Error(String),
    /// The panel ended by itself (not because it was closed). Sent last.
    Ended(String),
}

fn plain_text(text: &str, newlines: bool) -> bool {
    !text.trim().is_empty()
        && text
            .chars()
            .all(|c| !c.is_control() || newlines && (c == '\n' || c == '\t'))
}

fn parse_line(line: &[u8], ready: bool) -> Result<PanelEvent, &'static str> {
    let value: Value = serde_json::from_slice(line).map_err(|_| "not a JSON object")?;
    let object = value.as_object().ok_or("not a JSON object")?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .ok_or("a required field is missing or not a string")
    };
    match text("type")? {
        "ready" if !ready => loopback_url(text("url")?)
            .map(|url| {
                if object.get("scope").and_then(Value::as_str) == Some("project") {
                    PanelEvent::WorkspaceReady(url)
                } else {
                    PanelEvent::Ready(url)
                }
            })
            .ok_or("the address is not http://127.0.0.1:PORT/"),
        "ready" => Err("ready was already sent"),
        "open_thread" if ready => {
            let thread = text("thread")?;
            let request = object
                .contains_key("request")
                .then(|| text("request"))
                .transpose()?;
            if !smaller_talk_domain::valid_id(thread)
                || request.is_some_and(|id| !smaller_talk_domain::valid_id(id))
            {
                return Err("invalid thread or request");
            }
            Ok(PanelEvent::OpenThread {
                focus: object.get("focus").and_then(Value::as_u64),
                thread: thread.into(),
                request: request.map(str::to_owned),
            })
        }
        "draft" if ready => {
            let text = text("text")?;
            if text.len() <= MAX_DRAFT_BYTES && plain_text(text, true) {
                if object.contains_key("title") {
                    let title = object["title"].as_str().ok_or("invalid draft title")?;
                    if !plain_text(title, false) || title.chars().count() > 160 {
                        return Err("invalid draft title");
                    }
                    let prompt = match object.get("prompt") {
                        None => None,
                        Some(Value::String(s))
                            if s.len() <= 400
                                && plain_text(s, false)
                                && !s.trim_start().starts_with('/')
                                && !s.contains('$') =>
                        {
                            Some(s.clone())
                        }
                        _ => return Err("invalid draft prompt"),
                    };
                    Ok(PanelEvent::Context {
                        focus: object.get("focus").and_then(Value::as_u64),
                        prompt,
                        title: title.to_owned(),
                        text: text.to_owned(),
                    })
                } else {
                    Ok(PanelEvent::Draft(text.to_owned()))
                }
            } else {
                Err("the draft is empty, too long or not plain text")
            }
        }
        "draft" => Err("draft before ready"),
        "error" => {
            let text = text("text")?;
            if text.chars().count() <= MAX_ERROR_CHARS && plain_text(text, false) {
                Ok(PanelEvent::Error(text.to_owned()))
            } else {
                Err("the error is empty, too long or not one line of text")
            }
        }
        _ => Err("unknown message type"),
    }
}

/// Context for a panel explicitly paired with the installed chat extension.
#[derive(Default)]
pub struct PanelConversation {
    pub chat: Option<(uuid::Uuid, String)>,
    pub threads: Vec<String>,
    pub selected: Option<String>,
}

pub struct PanelProcess {
    focus: watch::Sender<String>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl PanelProcess {
    /// Start `manifest`'s program for `project` and report through `emit` (called from the
    /// runtime, not the caller's thread). `Ended` is sent at most once, last, and only when the
    /// panel stopped without being closed.
    pub fn start(
        runtime: &tokio::runtime::Handle,
        manifest: PanelManifest,
        project: PathBuf,
        emit: impl Fn(PanelEvent) + Send + Sync + 'static,
    ) -> Self {
        Self::start_for_chat(runtime, manifest, project, None, None, emit)
    }

    pub fn start_for_chat(
        runtime: &tokio::runtime::Handle,
        manifest: PanelManifest,
        project: PathBuf,
        unpaired_chat: Option<uuid::Uuid>,
        conversation: Option<PanelConversation>,
        emit: impl Fn(PanelEvent) + Send + Sync + 'static,
    ) -> Self {
        let (stop, stopped) = watch::channel(false);
        let (focus, changes) = watch::channel(String::new());
        let task = runtime.spawn(async move {
            if let Some(reason) = serve(
                &manifest,
                &project,
                unpaired_chat,
                conversation,
                &emit,
                stopped,
                changes,
            )
            .await
            {
                emit(PanelEvent::Ended(reason));
            }
        });
        Self { stop, task, focus }
    }

    /// Only the most recent focus matters. A workspace panel must echo its generation.
    pub fn focus_changed(&self, generation: u64, chat: Option<(uuid::Uuid, String)>) {
        let mut update = json!({"type":"focus", "focus":generation});
        if let Some((id, title)) = chat {
            update["chat"] = json!(id);
            update["chat_title"] = json!(title);
        }
        self.focus.send_replace(format!("{update}\n"));
    }

    /// For a chat-bound Model View process only. Coalesce complete snapshots, never deltas.
    pub fn model_marks(&self, keys: &[String], review: Option<(&str, usize)>, generation: u64) {
        let update = json!({"type":"marks", "keys":keys, "review":review, "generation":generation});
        self.focus.send_replace(format!("{update}\n"));
    }

    /// Ask the program to finish. Returns at once.
    pub fn close(&self) {
        let _ = self.stop.send(true);
    }

    /// Close and wait for the program to be gone, for at most a few seconds.
    pub async fn stop(mut self) {
        self.close();
        // GPUI polls this future outside Tokio on quit. The spawned task owns
        // the exit deadline and kill fallback, so only await its handle here.
        let _ = (&mut self.task).await;
    }
}

impl Drop for PanelProcess {
    fn drop(&mut self) {
        self.close();
    }
}

/// Run the panel until it ends. `Some(reason)` when it ended on its own.
async fn serve(
    manifest: &PanelManifest,
    project: &Path,
    unpaired_chat: Option<uuid::Uuid>,
    conversation: Option<PanelConversation>,
    emit: &(impl Fn(PanelEvent) + Sync),
    mut stopped: watch::Receiver<bool>,
    mut changes: watch::Receiver<String>,
) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let Some(project) = project.to_str().filter(|_| project.is_absolute()) else {
        return Some("the project folder is not an absolute UTF-8 path".into());
    };
    let executable = std::fs::metadata(&manifest.command)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    if !executable {
        return Some(format!(
            "{} is not an executable file",
            manifest.command.display()
        ));
    }
    let mut command = Command::new(&manifest.command);
    command
        .args(&manifest.args)
        .env_clear()
        .env("PATH", PANEL_PATH)
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    if let Some(folder) = manifest.command.parent() {
        command.current_dir(folder);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Some(format!("could not start the panel: {error}")),
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill().await;
        return Some("the panel has no stdio".into());
    };
    let mut open = json!({"type": "open", "protocol": PROTOCOL, "project": project});
    if manifest.include_chat_id
        && let Some(chat) = unpaired_chat
    {
        open["chat"] = json!(chat);
    }
    if let Some(context) = conversation {
        open["focus"] = json!(0);
        open["threads"] = json!(context.threads);
        if let Some((chat, title)) = context.chat {
            open["chat"] = json!(chat.to_string());
            open["chat_title"] = json!(title);
        }
        if let Some(selected) = context.selected {
            open["selected_thread"] = json!(selected);
        }
    }
    let open = format!("{open}\n");
    let ended = match async {
        stdin.write_all(open.as_bytes()).await?;
        stdin.flush().await
    }
    .await
    {
        Ok(()) => tokio::select! {
            reason = converse(stdout, emit, &mut stopped) => reason,
            reason = async {
                while changes.changed().await.is_ok() {
                    let line = changes.borrow_and_update().clone();
                    if stdin.write_all(line.as_bytes()).await.is_err() {
                        return Some("the panel stopped receiving focus changes".into());
                    }
                }
                None
            } => reason,
        },
        Err(_) => Some("the panel did not accept its first message".into()),
    };
    // Closing stdin is the request to exit. A panel that ignores it is killed.
    drop(stdin);
    if tokio::time::timeout(STOP_GRACE, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
    ended
}

async fn converse(
    stdout: tokio::process::ChildStdout,
    emit: &(impl Fn(PanelEvent) + Sync),
    stopped: &mut watch::Receiver<bool>,
) -> Option<String> {
    let mut reader = BufReader::new(stdout);
    let mut buffer = Vec::new();
    let (mut ready, mut invalid) = (false, 0u32);
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if *stopped.borrow() {
            return None;
        }
        let read = tokio::select! {
            read = wire::read_line(&mut reader, &mut buffer) => read,
            _ = stopped.changed() => return None,
            () = tokio::time::sleep_until(deadline), if !ready => {
                return Some("the panel did not become ready".into());
            }
        };
        let problem = match read {
            Ok(Line::Text) => match parse_line(&buffer, ready) {
                Ok(event) => {
                    ready |= matches!(event, PanelEvent::Ready(_) | PanelEvent::WorkspaceReady(_));
                    emit(event);
                    None
                }
                Err(why) => Some(why),
            },
            Ok(Line::TooLong) => Some("line too long"),
            Ok(Line::Closed) | Err(_) => {
                return Some(if ready {
                    "the panel exited".into()
                } else {
                    "the panel exited before it was ready".into()
                });
            }
        };
        if problem.is_some() {
            invalid += 1;
            if invalid >= MAX_INVALID_LINES {
                return Some("the panel sent too many invalid lines".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_must_be_literal_loopback_http_with_a_port_and_root_path() {
        assert_eq!(
            loopback_url("http://127.0.0.1:8080/").as_deref(),
            Some("http://127.0.0.1:8080/")
        );
        for bad in [
            "http://127.0.0.1/",
            "http://127.0.0.1:/",
            "http://127.0.0.1:0/",
            "http://127.0.0.1:08080/",
            "http://127.0.0.1:65536/",
            "http://127.0.0.1:80a/",
            "http://127.0.0.1:8080",
            "http://127.0.0.1:8080/x",
            "http://127.0.0.1:8080/?q=1",
            "http://127.0.0.1:8080/#x",
            "http://127.0.0.1:8080//",
            "https://127.0.0.1:8080/",
            "http://localhost:8080/",
            "http://[::1]:8080/",
            "http://127.1:8080/",
            "http://user@127.0.0.1:8080/",
            "http://127.0.0.1:8080@evil.example:80/",
            "http://example.com:8080/",
            " http://127.0.0.1:8080/",
            "file:///etc/passwd",
            "",
        ] {
            assert_eq!(loopback_url(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn manifests_are_strict() {
        let ok = r#"{"id":"a-b","name":"A B","command":"/bin/x","args":["y"]}"#;
        let panel = PanelManifest::parse(ok).unwrap();
        assert!(!panel.include_chat_id);
        let opted = ok.replace("{", r#"{"include_chat_id":true,"#);
        assert!(PanelManifest::parse(&opted).unwrap().include_chat_id);
        assert!(PanelManifest::parse(&opted.replace("true", "1")).is_err());
        assert_eq!(
            (panel.id.as_str(), panel.name.as_str(), panel.args.len()),
            ("a-b", "A B", 1)
        );
        assert_eq!(panel.icon, PanelIcon::Generic);
        for (name, icon) in [
            ("cube", PanelIcon::Cube),
            ("sphere", PanelIcon::Generic),
            ("/etc/passwd", PanelIcon::Generic),
        ] {
            let with = ok.replace("{", &format!(r#"{{"icon":"{name}","#));
            assert_eq!(PanelManifest::parse(&with).unwrap().icon, icon, "{name}");
        }
        assert!(PanelManifest::parse(&ok.replace("{", r#"{"icon":1,"#)).is_err());
        for bad in [
            r#"{"id":"a","name":"A","command":"rel/x"}"#,
            r#"{"id":"a/b","name":"A","command":"/x"}"#,
            r#"{"id":"","name":"A","command":"/x"}"#,
            r#"{"id":"a","name":"","command":"/x"}"#,
            r#"{"id":"a","name":"A\nB","command":"/x"}"#,
            r#"{"id":"a","command":"/x"}"#,
            r#"{"id":"a","name":"A","command":"/x","args":[1]}"#,
            r#"{"id":"a","name":"A","command":"/x","extra":1}"#,
            "[]",
            "nope",
        ] {
            assert!(PanelManifest::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn discovery_lists_valid_manifests_and_reports_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("b.json", r#"{"id":"b","name":"B","command":"/x"}"#);
        write("a.json", r#"{"id":"a","name":"A","command":"/x"}"#);
        write("wrong.json", r#"{"id":"c","name":"C","command":"/x"}"#);
        write("broken.json", "{");
        write("notes.txt", "ignored");
        let (panels, problems) = discover_panels(dir.path());
        let ids: Vec<_> = panels.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(problems.len(), 2);
        assert_eq!(discover_panels(&dir.path().join("missing")).0, []);
        // Removing a manifest removes the panel at the next discovery.
        std::fs::remove_file(dir.path().join("a.json")).unwrap();
        let ids: Vec<_> = discover_panels(dir.path())
            .0
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, ["b"]);
    }

    #[test]
    fn lines_are_validated_and_ordered() {
        let line = |text: &str, ready| parse_line(text.as_bytes(), ready);
        assert_eq!(
            line(r#"{"type":"ready","url":"http://127.0.0.1:9/"}"#, false),
            Ok(PanelEvent::Ready("http://127.0.0.1:9/".into()))
        );
        assert!(line(r#"{"type":"ready","url":"http://127.0.0.1:9/"}"#, true).is_err());
        assert!(line(r#"{"type":"ready","url":"http://evil.example/"}"#, false).is_err());
        assert_eq!(
            line(r#"{"type":"draft","text":"a\n\tb é"}"#, true),
            Ok(PanelEvent::Draft("a\n\tb é".into()))
        );
        assert_eq!(
            line(r#"{"type":"draft","title":"Item","text":"body"}"#, true),
            Ok(PanelEvent::Context {
                focus: None,
                prompt: None,
                title: "Item".into(),
                text: "body".into()
            })
        );
        assert!(line(r#"{"type":"draft","title":"a\nb","text":"body"}"#, true).is_err());
        assert!(matches!(
            line(
                r#"{"type":"ready","scope":"project","url":"http://127.0.0.1:9/"}"#,
                false
            ),
            Ok(PanelEvent::WorkspaceReady(_))
        ));
        assert!(
            line(
                r#"{"type":"draft","title":"Item","text":"body","prompt":"/run echo test"}"#,
                true
            )
            .is_err()
        );
        // A draft needs a ready panel, plain text and the size limit.
        assert!(line(r#"{"type":"open_thread","thread":"a"}"#, false).is_err());
        assert!(line(r#"{"type":"open_thread","thread":"bad key"}"#, true).is_err());
        assert_eq!(
            line(
                r#"{"type":"open_thread","thread":"a","request":"q1"}"#,
                true
            ),
            Ok(PanelEvent::OpenThread {
                focus: None,
                thread: "a".into(),
                request: Some("q1".into())
            })
        );
        assert!(line(r#"{"type":"draft","text":"x"}"#, false).is_err());
        assert!(line(r#"{"type":"draft","text":"  "}"#, true).is_err());
        assert!(line(r#"{"type":"draft","text":"a\u0000b"}"#, true).is_err());
        assert!(line(r#"{"type":"draft","text":"a\rb"}"#, true).is_err());
        assert!(line(r#"{"type":"draft","text":"a\u001b[0m"}"#, true).is_err());
        let exact = "é".repeat(MAX_DRAFT_BYTES / 2);
        assert!(line(&json!({"type":"draft","text":exact}).to_string(), true).is_ok());
        let over = format!("{exact}x");
        assert!(line(&json!({"type":"draft","text":over}).to_string(), true).is_err());
        assert!(line(r#"{"type":"error","text":"Nope"}"#, false).is_ok());
        assert!(line(r#"{"type":"error","text":"a\nb"}"#, false).is_err());
        assert!(line(r#"{"type":"send","text":"x"}"#, true).is_err());
        assert!(line(r#"{"text":"x"}"#, true).is_err());
        assert!(line("[]", true).is_err());
    }
}
