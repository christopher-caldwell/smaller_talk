//! Runs the one local executable the user configured for one binding and speaks [`wire`] with it.
//!
//! The host starts it with a cleared environment, no arguments but the configured ones and no
//! stderr. It sees nothing of the chat: not its history, its draft, its tools or the model.
pub(crate) mod wire;
use wire::Inbound;

use smaller_talk_application::{DiagnosticEvent, ExtensionService, OutboundAnswer, ResolveOutcome};
use smaller_talk_domain::ExtensionConnection;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use uuid::Uuid;

/// Invalid lines tolerated in one connection before the host stops the extension for good.
const MAX_INVALID_LINES: u32 = 20;
const STOP_GRACE: Duration = Duration::from_secs(2);

/// What the user wrote to enable the extension. Without the file, nothing runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionConfig {
    pub panel: Option<String>,
    pub share_thread_history: bool,
    pub id: String,
    pub chat: Uuid,
    pub command: PathBuf,
    pub args: Vec<String>,
}

impl ExtensionConfig {
    /// `Ok(None)` when the file does not exist.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        Self::parse(&text).map(Some)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|error| format!("not valid JSON: {error}"))?;
        let object = value.as_object().ok_or("expected a JSON object")?;
        if let Some(unknown) = object.keys().find(|key| {
            ![
                "id",
                "chat",
                "command",
                "args",
                "panel",
                "share_thread_history",
            ]
            .contains(&key.as_str())
        }) {
            return Err(format!("unknown field {unknown:?}"));
        }
        let text = |key: &str| {
            object
                .get(key)
                .and_then(serde_json::Value::as_str)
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
        let panel = if object.contains_key("panel") {
            let panel = text("panel")?;
            if panel.is_empty()
                || panel.len() > 64
                || !panel
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err("invalid paired panel id".into());
            }
            Some(panel.to_owned())
        } else {
            None
        };
        let chat = Uuid::parse_str(text("chat")?).map_err(|_| "\"chat\" must be a chat id")?;
        let command = PathBuf::from(text("command")?);
        if !command.is_absolute() {
            return Err("\"command\" must be an absolute path".into());
        }
        let args = match object.get("args") {
            None => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or("\"args\" must be strings")
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err("\"args\" must be a list of strings".into()),
        };
        let share_thread_history = match object.get("share_thread_history") {
            None => false,
            Some(serde_json::Value::Bool(value)) if panel.is_some() => *value,
            _ => return Err("share_thread_history requires a paired panel and a boolean".into()),
        };
        Ok(Self {
            share_thread_history,
            panel,
            id: id.to_owned(),
            chat,
            command,
            args,
        })
    }
}

/// How soon a child that exited is started again.
#[derive(Clone, Copy, Debug)]
pub struct Backoff {
    pub first: Duration,
    pub longest: Duration,
    /// A child that ran this long starts the delays over.
    pub steady: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(1),
            longest: Duration::from_secs(30),
            steady: Duration::from_secs(10),
        }
    }
}

/// Why an extension program is not running.
pub type Failure = Arc<Mutex<Option<String>>>;

/// The running extension. Stop it when the app quits.
pub struct ExtensionSupervisor {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl ExtensionSupervisor {
    pub fn start(
        runtime: &tokio::runtime::Handle,
        config: ExtensionConfig,
        service: Arc<ExtensionService>,
        backoff: Backoff,
    ) -> Self {
        Self::spawn(runtime, config, service, backoff, None)
    }

    /// Like `start`, also keeping in `failure` why the program last exited early: the last line
    /// it wrote to stderr. It is held in memory only.
    pub fn start_reporting(
        runtime: &tokio::runtime::Handle,
        config: ExtensionConfig,
        service: Arc<ExtensionService>,
        backoff: Backoff,
        failure: Failure,
    ) -> Self {
        Self::spawn(runtime, config, service, backoff, Some(failure))
    }

    fn spawn(
        runtime: &tokio::runtime::Handle,
        config: ExtensionConfig,
        service: Arc<ExtensionService>,
        backoff: Backoff,
        failure: Option<Failure>,
    ) -> Self {
        let (stop, stopped) = watch::channel(false);
        let task = runtime.spawn(supervise(config, service, backoff, stopped, failure));
        Self { stop, task }
    }

    pub async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

enum Ended {
    Stopped,
    Exited(Duration),
    Fatal(String),
}

async fn supervise(
    config: ExtensionConfig,
    service: Arc<ExtensionService>,
    backoff: Backoff,
    mut stopped: watch::Receiver<bool>,
    failure: Option<Failure>,
) {
    let mut delay = backoff.first;
    let report = |why: Option<String>| {
        if let Some(failure) = &failure {
            *failure.lock().unwrap_or_else(|e| e.into_inner()) = why;
        }
    };
    loop {
        service.starting();
        let last_words = failure.as_ref().map(|_| Failure::default());
        match run_once(&config, &service, &mut stopped, last_words.clone()).await {
            Ended::Stopped => {
                service.disconnected(ExtensionConnection::Disconnected);
                return;
            }
            Ended::Fatal(why) => {
                report(Some(why.clone()));
                DiagnosticEvent::new("extension", "stopped")
                    .chat(config.chat)
                    .detail(why.clone())
                    .record();
                service.disconnected(ExtensionConnection::Stopped(why));
                return;
            }
            Ended::Exited(lived) => {
                if let Some(last_words) = last_words {
                    let line = last_words.lock().unwrap_or_else(|e| e.into_inner()).take();
                    report(Some(line.unwrap_or_else(|| "the program exited".into())));
                }
                service.disconnected(ExtensionConnection::Disconnected);
                delay = if lived >= backoff.steady {
                    backoff.first
                } else {
                    (delay * 2).min(backoff.longest)
                };
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    _ = stopped.changed() => return,
                }
            }
        }
    }
}

async fn run_once(
    config: &ExtensionConfig,
    service: &ExtensionService,
    stopped: &mut watch::Receiver<bool>,
    last_words: Option<Failure>,
) -> Ended {
    let mut command = Command::new(&config.command);
    command
        .args(&config.args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if last_words.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    if let Some(folder) = config.command.parent() {
        command.current_dir(folder);
    }
    let started = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Ended::Fatal(format!("could not start the extension: {error}")),
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Ended::Fatal("the extension has no stdio".into());
    };
    let stderr = child
        .stderr
        .take()
        .zip(last_words)
        .map(|(stderr, into)| tokio::spawn(keep_last_line(stderr, into)));
    let (link, mut outbound) = mpsc::unbounded_channel::<OutboundAnswer>();
    let writer = tokio::spawn(async move {
        if stdin.write_all(wire::hello().as_bytes()).await.is_err() {
            return;
        }
        while let Some(answer) = outbound.recv().await {
            if stdin
                .write_all(wire::answer(&answer).as_bytes())
                .await
                .is_err()
                || stdin.flush().await.is_err()
            {
                return;
            }
        }
        // Closing stdin tells a well-behaved extension to finish.
    });
    if let Err(error) = service.connected(link).await {
        writer.abort();
        let _ = child.kill().await;
        return Ended::Fatal(error.to_string());
    }
    DiagnosticEvent::new("extension", "connected")
        .chat(config.chat)
        .record();

    let mut reader = BufReader::new(stdout);
    let mut buffer = Vec::new();
    let mut invalid = 0u32;
    let ended = loop {
        let read = tokio::select! {
            read = wire::read_line(&mut reader, &mut buffer) => read,
            _ = stopped.changed() => break Ended::Stopped,
        };
        let problem = match read {
            Ok(wire::Line::Text) => match wire::parse_line(&buffer) {
                Ok(inbound) => handle(service, inbound).await,
                Err(why) => Some(why.to_owned()),
            },
            Ok(wire::Line::TooLong) => Some("line too long".to_owned()),
            Ok(wire::Line::Closed) | Err(_) => break Ended::Exited(started.elapsed()),
        };
        if let Some(why) = problem {
            invalid += 1;
            DiagnosticEvent::new("extension", "invalid_line")
                .chat(config.chat)
                .fact("count", invalid)
                .detail(why)
                .record();
            if invalid >= MAX_INVALID_LINES {
                break Ended::Fatal("the extension sent too many invalid lines".into());
            }
        }
    };
    // The writer owns stdin. Dropping the link ends it, which closes the pipe.
    service.disconnected(ExtensionConnection::Disconnected);
    // A child may stop draining stdin. Pending answers are durable and replayed
    // on reconnect, so never wait on a full pipe before starting the exit grace.
    writer.abort();
    let _ = writer.await;
    if tokio::time::timeout(STOP_GRACE, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
    if let Some(mut stderr) = stderr
        && tokio::time::timeout(STOP_GRACE, &mut stderr).await.is_err()
    {
        stderr.abort();
    }
    ended
}

/// Drain stderr, keeping only its last non-blank line.
async fn keep_last_line(stderr: tokio::process::ChildStderr, into: Failure) {
    let mut reader = BufReader::new(stderr);
    let mut buffer = Vec::new();
    loop {
        match wire::read_line(&mut reader, &mut buffer).await {
            Ok(wire::Line::Text) => {
                let line: String = String::from_utf8_lossy(&buffer)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(300)
                    .collect();
                if !line.trim().is_empty() {
                    *into.lock().unwrap_or_else(|e| e.into_inner()) = Some(line);
                }
            }
            Ok(wire::Line::TooLong) => {}
            Ok(wire::Line::Closed) | Err(_) => return,
        }
    }
}

/// Apply one valid line. The text of a problem, if any, is for the diagnostic log only.
async fn handle(service: &ExtensionService, inbound: Inbound) -> Option<String> {
    match inbound {
        Inbound::Request(request) => service.receive(request).await.err().map(|e| e.to_string()),
        Inbound::Ack(id) => match service.acknowledge(&id).await {
            Ok(ResolveOutcome::Resolved | ResolveOutcome::AlreadyResolved) => None,
            Ok(ResolveOutcome::NotAnswered) => Some("acknowledged an unanswered request".into()),
            Ok(ResolveOutcome::Unknown) => Some("acknowledged an unknown request".into()),
            Err(error) => Some(error.to_string()),
        },
    }
}
