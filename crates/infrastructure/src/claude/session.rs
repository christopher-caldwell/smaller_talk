use std::{
    collections::HashMap,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};

use serde_json::Value;
use smaller_talk_application::{DiagnosticEvent, ExecutionError};

use crate::live_processes::{LiveProcesses, ProcessTracking, ask_to_stop};
use tokio::{
    process::{Child, ChildStdin},
    sync::{Mutex, OwnedMutexGuard, mpsc},
    task::AbortHandle,
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

const IDLE_LIMIT: Duration = Duration::from_secs(120);
const FRESHNESS_LIMIT: Duration = Duration::from_secs(15 * 60);
/// How long Claude gets to stop the background commands it started before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);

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
    /// Taken only to stop the process.
    child: Option<Child>,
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
    /// Turns as the stdout reader saw them, and as turns reading the process read them. A
    /// turn skips what came before its own message; that counts as read too.
    seen: TurnCount,
    read: TurnCount,
    /// While parked: the chat, and where to say that Claude started a turn by itself.
    parked: Option<(Uuid, mpsc::UnboundedSender<Uuid>)>,
}

/// Counts the main agent's turns that did something. When several background tasks end
/// together, Claude starts one turn for each, and all but one end at once with nothing to say.
#[derive(Default)]
struct TurnCount {
    /// Claude sent a turn's `init` and not yet its `result`.
    in_turn: bool,
    /// The current turn has sent output or asked for something.
    acted: bool,
    turns_that_acted: u64,
}

/// What one frame meant for the turn it belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TurnFrame {
    /// The turn's first output or request.
    FirstAction,
    /// A turn ended without output or requests.
    EndedEmpty,
    Other,
}

impl TurnCount {
    fn observe(&mut self, frame: &Value) -> TurnFrame {
        let main_agent = frame["parent_tool_use_id"].is_null();
        match frame["type"].as_str() {
            Some("system") if frame["subtype"] == "init" => {
                self.in_turn = true;
                self.acted = false;
                TurnFrame::Other
            }
            Some("result") => {
                let empty = self.in_turn && !self.acted;
                self.in_turn = false;
                if empty {
                    TurnFrame::EndedEmpty
                } else {
                    TurnFrame::Other
                }
            }
            Some("assistant" | "stream_event" | "control_request")
                if main_agent && self.in_turn && !self.acted =>
            {
                self.acted = true;
                self.turns_that_acted += 1;
                TurnFrame::FirstAction
            }
            _ => TurnFrame::Other,
        }
    }
}

impl ProcessWatch {
    /// Takes in one frame, before the turn reading this process sees it.
    pub(super) fn observe(&self, frame: &Value) {
        let mut state = self.state.lock().expect("process watch");
        if frame["type"] == "system" && frame["subtype"] == "background_tasks_changed" {
            state.tasks = frame["tasks"].as_array().map_or(0, Vec::len);
        }
        // Nothing writes to a parked process, so a turn it starts is Claude's own: the
        // follow-up to background work that ended. It is worth showing once it does something.
        if state.seen.observe(frame) == TurnFrame::FirstAction
            && let Some((chat, follow_ups)) = &state.parked
        {
            let _ = follow_ups.send(*chat);
        }
    }

    /// Whether stopping the process now would lose work: a background task, or a turn Claude
    /// started by itself that the chat has not shown yet.
    pub(super) fn busy(&self) -> bool {
        let state = self.state.lock().expect("process watch");
        state.tasks > 0 || state.seen.in_turn || state.unread()
    }

    /// Whether a turn Claude started by itself did something no turn has read yet.
    pub(super) fn unread(&self) -> bool {
        self.state.lock().expect("process watch").unread()
    }

    /// A turn reading the process took in `frame`.
    pub(super) fn read(&self, frame: &Value) -> TurnFrame {
        self.state
            .lock()
            .expect("process watch")
            .read
            .observe(frame)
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
        self.seen.turns_that_acted > self.read.turns_that_acted
    }
}

impl ClaudeProcess {
    pub fn new(
        child: Child,
        stdin: ChildStdin,
        incoming: mpsc::Receiver<Result<Value, ExecutionError>>,
        commands: Vec<String>,
        started_at: Instant,
        watch: Arc<ProcessWatch>,
    ) -> Self {
        Self {
            child: Some(child),
            stdin,
            incoming,
            commands,
            started_at,
            watch,
        }
    }

    fn running(&mut self) -> Result<bool, ExecutionError> {
        match self.child.as_mut() {
            Some(child) => Ok(child.try_wait().map_err(process_error)?.is_none()),
            None => Ok(false),
        }
    }

    async fn terminate(mut self) -> Result<(), ExecutionError> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        if child.try_wait().map_err(process_error)?.is_some() {
            return Ok(());
        }
        // Killed outright, Claude leaves its background commands running with nothing to
        // stop them, such as a dev server holding its port. Asked to stop, it stops them.
        if self.watch.tasks() > 0 {
            return stop(child).await;
        }
        child.kill().await.map_err(process_error)?;
        Ok(())
    }
}

/// A turn that is stopped or fails drops its process. Killed outright, Claude would leave the
/// command it was running going, with nothing left to stop it; asked to stop, it stops the
/// command and exits. Closing its input is not enough: Claude keeps running.
impl Drop for ClaudeProcess {
    fn drop(&mut self) {
        if let Some(child) = self.child.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(stop(child));
        }
    }
}

/// SIGTERM, then a kill if Claude has not exited after `STOP_GRACE`.
async fn stop(mut child: Child) -> Result<(), ExecutionError> {
    if let Some(pid) = child.id() {
        ask_to_stop(pid);
        if timeout(STOP_GRACE, child.wait()).await.is_ok() {
            return Ok(());
        }
    }
    child.kill().await.map_err(process_error)
}

fn process_error(error: std::io::Error) -> ExecutionError {
    ExecutionError::with_source("Could not stop the previous Claude process", error)
}

pub(crate) struct ClaudeSessions {
    idle: Mutex<Vec<IdleSession>>,
    /// Every Claude process still running, parked or in a turn.
    live: LiveProcesses,
    leases: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    follow_ups: mpsc::UnboundedSender<Uuid>,
    follow_up_receiver: std::sync::Mutex<Option<mpsc::UnboundedReceiver<Uuid>>>,
}

impl Default for ClaudeSessions {
    fn default() -> Self {
        let (follow_ups, receiver) = mpsc::unbounded_channel();
        Self {
            idle: Mutex::default(),
            live: LiveProcesses::default(),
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
    /// Note a started process until it ends, so it can be stopped with the app.
    pub(super) fn track(&self, pid: u32) -> ProcessTracking {
        self.live.track(pid)
    }

    /// Ask every Claude process to stop, as the app quits.
    pub(crate) fn stop_all(&self) {
        self.live.ask_all_to_stop();
    }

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
        let running = session.process.running()?;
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
                let running = matches!(idle[index].process.running(), Ok(true));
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
