use std::{
    collections::HashMap,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};

use serde_json::Value;
use smaller_talk_application::{DiagnosticEvent, ExecutionError};
use tokio::{
    process::{Child, ChildStdin},
    sync::{Mutex, OwnedMutexGuard, mpsc},
    task::AbortHandle,
    time::{Instant, sleep_until},
};
use uuid::Uuid;

const IDLE_LIMIT: Duration = Duration::from_secs(120);
const FRESHNESS_LIMIT: Duration = Duration::from_secs(15 * 60);

#[derive(PartialEq, Eq)]
pub(super) struct Startup {
    pub executable: PathBuf,
    pub revision: u64,
    pub workspace: PathBuf,
    pub arguments: Vec<OsString>,
    /// Set in the process's environment, not its arguments. Part of the comparison, so a
    /// process is never reused with a different chat's token.
    pub linked_chats_token: Option<String>,
}

impl Startup {
    /// The name the app's linked-chat server has in this process's `--mcp-config`.
    pub(super) fn linked_chats_server(&self) -> Option<String> {
        let at = self.arguments.iter().position(|a| a == "--mcp-config")?;
        let config: serde_json::Value =
            serde_json::from_str(self.arguments.get(at + 1)?.to_str()?).ok()?;
        config["mcpServers"].as_object()?.keys().next().cloned()
    }
}

pub(super) struct ClaudeProcess {
    pub child: Child,
    pub stdin: ChildStdin,
    pub incoming: mpsc::Receiver<Result<Value, ExecutionError>>,
    pub commands: Vec<String>,
    pub started_at: Instant,
    /// Kept current by the process's stdout reader, which sees every frame first.
    pub watch: Arc<ProcessWatch>,
}

/// What the stdout reader has seen that matters while the process is parked: background
/// work still running, and a turn Claude started by itself.
#[derive(Default)]
pub(super) struct ProcessWatch {
    state: std::sync::Mutex<WatchState>,
}

#[derive(Default)]
struct WatchState {
    /// Background tasks Claude reports as running: shell commands, monitors and agents.
    tasks: usize,
    /// Claude sent a turn's `init` and not yet its `result`.
    in_turn: bool,
    /// Turns that ended, as the reader saw them and as turns read them. A turn reading the
    /// process skips what came before its own message, which counts as read.
    results_seen: u64,
    results_read: u64,
    /// While parked: the chat, and where to say that Claude started a turn by itself.
    parked: Option<(Uuid, mpsc::UnboundedSender<Uuid>)>,
}

impl ProcessWatch {
    /// Takes in one frame, before the turn reading this process sees it.
    pub(super) fn observe(&self, frame: &Value) {
        let mut state = self.state.lock().expect("process watch");
        match (frame["type"].as_str(), frame["subtype"].as_str()) {
            (Some("system"), Some("background_tasks_changed")) => {
                state.tasks = frame["tasks"].as_array().map_or(0, Vec::len);
            }
            (Some("system"), Some("init")) => {
                state.in_turn = true;
                // Nothing writes to a parked process, so a turn it starts is Claude's own:
                // the follow-up to background work that ended.
                if let Some((chat, follow_ups)) = &state.parked {
                    let _ = follow_ups.send(*chat);
                }
            }
            (Some("result"), _) => {
                state.in_turn = false;
                state.results_seen += 1;
            }
            _ => {}
        }
    }

    /// Whether stopping the process now would lose work: a background task, or a turn Claude
    /// started by itself that the chat has not shown yet.
    pub(super) fn busy(&self) -> bool {
        let state = self.state.lock().expect("process watch");
        state.tasks > 0 || state.unread()
    }

    /// Whether a turn Claude started by itself has frames no turn has read yet.
    pub(super) fn unread(&self) -> bool {
        self.state.lock().expect("process watch").unread()
    }

    /// A turn reading the process took in a `result`.
    pub(super) fn read_result(&self) {
        self.state.lock().expect("process watch").results_read += 1;
    }

    fn tasks(&self) -> usize {
        self.state.lock().expect("process watch").tasks
    }

    fn park(&self, chat: Uuid, follow_ups: mpsc::UnboundedSender<Uuid>) {
        let mut state = self.state.lock().expect("process watch");
        // A turn's frames end with its `result`, so a turn begun after the last one read was
        // started by Claude, and nobody has read it yet.
        if state.unread() {
            let _ = follow_ups.send(chat);
        }
        state.parked = Some((chat, follow_ups));
    }

    fn unpark(&self) {
        self.state.lock().expect("process watch").parked = None;
    }
}

impl WatchState {
    fn unread(&self) -> bool {
        self.in_turn || self.results_seen > self.results_read
    }
}

impl ClaudeProcess {
    async fn terminate(mut self) -> Result<(), ExecutionError> {
        if self.child.try_wait().map_err(process_error)?.is_none() {
            self.child.kill().await.map_err(process_error)?;
        }
        Ok(())
    }
}

fn process_error(error: std::io::Error) -> ExecutionError {
    ExecutionError::with_source("Could not stop the previous Claude process", error)
}

pub(crate) struct ClaudeSessions {
    idle: Mutex<Vec<IdleSession>>,
    leases: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    follow_ups: mpsc::UnboundedSender<Uuid>,
    follow_up_receiver: std::sync::Mutex<Option<mpsc::UnboundedReceiver<Uuid>>>,
}

impl Default for ClaudeSessions {
    fn default() -> Self {
        let (follow_ups, receiver) = mpsc::unbounded_channel();
        Self {
            idle: Mutex::default(),
            leases: Mutex::default(),
            follow_ups,
            follow_up_receiver: std::sync::Mutex::new(Some(receiver)),
        }
    }
}

struct IdleSession {
    token: Uuid,
    chat: Uuid,
    native_id: String,
    startup: Startup,
    process: ClaudeProcess,
    expiry: AbortHandle,
}

/// The conversation service serializes execution and compaction for each chat.
/// Keep just one idle child across chats and reap it before opening the same
/// native session with different startup settings or for compaction. A child with background
/// work still running stays too, since stopping it would stop that work.
impl ClaudeSessions {
    /// Each chat whose parked process started a turn by itself, as it happens. The first call
    /// takes the stream; later calls get nothing.
    pub(crate) fn follow_ups(&self) -> Option<mpsc::UnboundedReceiver<Uuid>> {
        self.follow_up_receiver
            .lock()
            .expect("follow-up receiver")
            .take()
    }

    pub(super) async fn lease(&self, native_id: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut leases = self.leases.lock().await;
            leases.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = leases.get(native_id).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(Mutex::new(()));
                leases.insert(native_id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }

    pub(super) async fn take(
        &self,
        chat: Uuid,
        native_id: Option<&str>,
        startup: Option<&Startup>,
    ) -> Result<Option<ClaudeProcess>, ExecutionError> {
        let mut idle = self.idle.lock().await;
        let Some(index) = idle.iter().position(|session| {
            session.chat == chat || native_id == Some(session.native_id.as_str())
        }) else {
            return Ok(None);
        };

        let mut session = idle.remove(index);
        session.expiry.abort();
        session.process.watch.unpark();
        let same_chat = session.chat == chat;
        let same_session = native_id == Some(session.native_id.as_str());
        let same_startup = startup == Some(&session.startup);
        // Restarting to reload instructions would stop background work, or lose the reply
        // Claude started when it ended, so it waits.
        let fresh =
            session.process.started_at.elapsed() < FRESHNESS_LIMIT || session.process.watch.busy();
        let running = session
            .process
            .child
            .try_wait()
            .map_err(process_error)?
            .is_none();
        if same_chat && same_session && same_startup && fresh && running {
            return Ok(Some(session.process));
        }
        DiagnosticEvent::new("claude", "process_replaced")
            .chat(session.chat)
            .fact("same_chat", same_chat)
            .fact("same_session", same_session)
            .fact("same_startup", same_startup)
            .fact("fresh", fresh)
            .fact("running", running)
            .fact("busy", session.process.watch.busy())
            .record();
        session.process.terminate().await?;
        Ok(None)
    }

    pub(super) async fn park(
        self: &Arc<Self>,
        chat: Uuid,
        native_id: String,
        startup: Startup,
        process: ClaudeProcess,
    ) {
        let mut idle = self.idle.lock().await;
        let mut kept = Vec::new();
        for previous in idle.drain(..) {
            // Another chat's background work keeps its process; an idle one makes way.
            if previous.chat != chat && previous.process.watch.busy() {
                kept.push(previous);
                continue;
            }
            previous.expiry.abort();
            DiagnosticEvent::new("claude", "process_replaced")
                .chat(previous.chat)
                .fact("by_chat", chat.to_string())
                .fact("busy", previous.process.watch.busy())
                .record();
            let _ = previous.process.terminate().await;
        }
        *idle = kept;
        DiagnosticEvent::new("claude", "process_parked")
            .chat(chat)
            .fact("idle_limit_ms", IDLE_LIMIT.as_millis() as u64)
            .fact("background_tasks", process.watch.tasks())
            .record();
        process.watch.park(chat, self.follow_ups.clone());
        let cache = Arc::downgrade(self);
        let token = Uuid::new_v4();
        let mut expires_at = Instant::now() + IDLE_LIMIT;
        // Any take or replacement aborts this task while holding the same lock.
        let expiry = tokio::spawn(async move {
            let mut kept_for_work = false;
            loop {
                sleep_until(expires_at).await;
                let Some(cache) = cache.upgrade() else {
                    return;
                };
                let mut idle = cache.idle.lock().await;
                let Some(index) = idle.iter().position(|session| session.token == token) else {
                    return;
                };
                let running = matches!(idle[index].process.child.try_wait(), Ok(None));
                // Background work would stop with the process, so it waits for the work.
                if running && idle[index].process.watch.busy() {
                    if !kept_for_work {
                        DiagnosticEvent::new("claude", "process_kept_for_background_work")
                            .chat(idle[index].chat)
                            .fact("background_tasks", idle[index].process.watch.tasks())
                            .record();
                        kept_for_work = true;
                    }
                    expires_at = Instant::now() + IDLE_LIMIT;
                    continue;
                }
                let session = idle.remove(index);
                DiagnosticEvent::new("claude", "process_expired")
                    .chat(session.chat)
                    .fact("running", running)
                    .fact("buffered_frames", session.process.incoming.len())
                    .record();
                let _ = session.process.terminate().await;
                return;
            }
        })
        .abort_handle();
        idle.push(IdleSession {
            token,
            chat,
            native_id,
            startup,
            process,
            expiry,
        });
    }
}
