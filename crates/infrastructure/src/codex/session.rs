//! One Codex app-server kept between turns, so a chat's next message skips startup: no new
//! process, no wait for connectors, and the prompt cache Codex's open connection keeps.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::Value;
use smaller_talk_application::{DiagnosticEvent, ExecutionError};
use tokio::{
    process::{Child, ChildStdin},
    sync::{Mutex, Notify, mpsc},
    task::AbortHandle,
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

use crate::live_processes::LiveProcesses;

const IDLE_LIMIT: Duration = Duration::from_secs(120);
/// Codex reads AGENTS.md and its config when a thread opens, so a long-lived process restarts.
const FRESHNESS_LIMIT: Duration = Duration::from_secs(15 * 60);
/// The app-server exits once its input closes, stopping the commands it started; this bounds
/// the wait before it is killed.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

pub(super) type Frames = mpsc::UnboundedReceiver<Result<Value, ExecutionError>>;

pub(super) struct CodexProcess {
    /// Both taken only to close the process.
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    incoming: Frames,
    pub thread_id: String,
    /// What the process was started with: reused only when the next turn's is the same.
    pub startup: Value,
    pub started_at: Instant,
    /// Kept current by the process's stdout reader, which sees every frame first.
    watch: Arc<ProcessWatch>,
    next_request: u64,
}

/// JSON-RPC ids for one turn. A reused process gets new ones, so a late reply to the previous
/// turn is never taken for this turn's.
pub(super) struct TurnRequests {
    pub turn: u64,
    pub steer: u64,
    pub status: u64,
}

impl CodexProcess {
    pub fn new(
        child: Child,
        stdin: ChildStdin,
        incoming: Frames,
        thread_id: String,
        startup: Value,
        watch: Arc<ProcessWatch>,
        next_request: u64,
    ) -> Self {
        Self {
            child: Some(child),
            stdin: Some(stdin),
            incoming,
            thread_id,
            startup,
            started_at: Instant::now(),
            watch,
            next_request,
        }
    }

    pub fn pipes(&mut self) -> (&mut ChildStdin, &mut Frames) {
        (
            self.stdin.as_mut().expect("open until the process closes"),
            &mut self.incoming,
        )
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    pub fn turn_requests(&mut self) -> TurnRequests {
        let first = self.next_request;
        self.next_request += 3;
        TurnRequests {
            turn: first,
            steer: first + 1,
            status: first + 2,
        }
    }

    fn running(&mut self) -> bool {
        matches!(self.child.as_mut().map(Child::try_wait), Some(Ok(None)))
    }

    /// Drop what arrived after the last turn ended, such as its final status change. `false`
    /// when the process is gone.
    fn discard_stale_frames(&mut self) -> bool {
        loop {
            match self.incoming.try_recv() {
                Ok(Ok(_)) => continue,
                Ok(Err(_)) | Err(mpsc::error::TryRecvError::Disconnected) => return false,
                Err(mpsc::error::TryRecvError::Empty) => return true,
            }
        }
    }

    async fn close(mut self) {
        if let (Some(child), Some(stdin)) = (self.child.take(), self.stdin.take()) {
            shut_down(child, stdin).await;
        }
    }
}

/// A turn that is stopped or fails drops its process. Killed outright, Codex would leave the
/// command it was running going, with nothing left to stop it; closing its input instead lets
/// it stop the command and exit.
impl Drop for CodexProcess {
    fn drop(&mut self) {
        if let (Some(child), Some(stdin)) = (self.child.take(), self.stdin.take())
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(shut_down(child, stdin));
        }
    }
}

async fn shut_down(mut child: Child, stdin: ChildStdin) {
    drop(stdin);
    if timeout(CLOSE_GRACE, child.wait()).await.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

/// The stdout reader tracks commands and disconnection even between turns.
#[derive(Default)]
pub(super) struct ProcessWatch {
    pub closed: Notify,
    pub parked: AtomicBool,
    running: std::sync::Mutex<HashSet<String>>,
}

impl ProcessWatch {
    pub fn observe(&self, frame: &Value) {
        let item = &frame["params"]["item"];
        if item["type"] != "commandExecution" {
            return;
        }
        let Some(id) = item["id"].as_str() else {
            return;
        };
        let mut running = self.running.lock().expect("running commands");
        match frame["method"].as_str() {
            Some("item/started") => {
                running.insert(id.to_owned());
            }
            Some("item/completed") => {
                running.remove(id);
            }
            _ => {}
        }
    }

    pub fn running(&self) -> usize {
        self.running.lock().expect("running commands").len()
    }
}

/// Which of a new thread's MCP servers are still starting. Codex lists the skills of
/// connector-backed plugins only once the connectors are ready, and appends the whole list
/// again to the thread whenever it changes, so a turn waits for them.
#[derive(Default)]
pub(super) struct ConnectorStartup {
    servers: HashMap<String, bool>,
}

impl ConnectorStartup {
    pub fn observe(&mut self, frame: &Value) {
        if frame["method"] == "mcpServer/startupStatus/updated"
            && let Some(name) = frame["params"]["name"].as_str()
        {
            let starting = frame["params"]["status"] == "starting";
            self.servers.insert(name.to_owned(), starting);
        }
    }

    pub fn reported(&self) -> usize {
        self.servers.len()
    }

    pub fn starting(&self) -> usize {
        self.servers.values().filter(|starting| **starting).count()
    }
}

struct IdleProcess {
    token: Uuid,
    chat: Uuid,
    process: CodexProcess,
    expiry: AbortHandle,
}

/// The conversation service serializes execution and compaction for each chat. Keep just one
/// idle process across chats, and close it before another process opens its thread. A process
/// with a command still running stays too, since closing it would stop the command.
#[derive(Default)]
pub(crate) struct CodexSessions {
    idle: Mutex<Vec<IdleProcess>>,
    /// Every Codex process still running, parked or in a turn.
    pub(super) live: LiveProcesses,
}

impl std::fmt::Debug for CodexSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CodexSessions")
            .finish_non_exhaustive()
    }
}

impl CodexSessions {
    /// Ask every Codex process to stop, with the commands it started, as the app quits.
    pub(crate) fn stop_all(&self) {
        self.live.ask_all_to_stop();
    }

    /// The idle process for this chat's thread, when it was started the same way and is
    /// still running.
    pub(super) async fn take(
        &self,
        chat: Uuid,
        thread_id: Option<&str>,
        startup: &Value,
    ) -> Option<CodexProcess> {
        let mut session = {
            let mut idle = self.idle.lock().await;
            let index = idle.iter().position(|session| {
                session.chat == chat || thread_id == Some(session.process.thread_id.as_str())
            })?;
            idle.remove(index)
        };
        session.expiry.abort();
        let same_thread = thread_id == Some(session.process.thread_id.as_str());
        let same_startup = &session.process.startup == startup;
        let busy = session.process.watch.running() > 0;
        // Restarting to reload instructions would stop a command still running, so it waits.
        let fresh = session.process.started_at.elapsed() < FRESHNESS_LIMIT || busy;
        session.process.watch.parked.store(false, Ordering::Release);
        let running = session.process.running() && session.process.discard_stale_frames();
        if session.chat == chat && same_thread && same_startup && fresh && running {
            return Some(session.process);
        }
        DiagnosticEvent::new("codex", "process_replaced")
            .chat(session.chat)
            .fact("same_chat", session.chat == chat)
            .fact("same_thread", same_thread)
            .fact("same_startup", same_startup)
            .fact("fresh", fresh)
            .fact("running", running)
            .fact("running_commands", session.process.watch.running())
            .record();
        // Closed before the next process opens the same thread.
        session.process.close().await;
        None
    }

    /// Close the idle process holding this thread, before another process changes it.
    pub(super) async fn close_thread(&self, thread_id: &str) {
        let closing: Vec<_> = {
            let mut idle = self.idle.lock().await;
            let (closing, kept) = idle
                .drain(..)
                .partition(|session| session.process.thread_id == thread_id);
            *idle = kept;
            closing
        };
        for session in closing {
            session.expiry.abort();
            session.process.close().await;
        }
    }

    pub(super) async fn park(self: &Arc<Self>, chat: Uuid, process: CodexProcess) {
        DiagnosticEvent::new("codex", "process_parked")
            .chat(chat)
            .fact("idle_limit_ms", IDLE_LIMIT.as_millis() as u64)
            .fact("running_commands", process.watch.running())
            .record();
        let watch = process.watch.clone();
        watch.parked.store(true, Ordering::Release);
        let sessions = Arc::downgrade(self);
        let token = Uuid::new_v4();
        let mut expires_at = Instant::now() + IDLE_LIMIT;
        let replaced: Vec<_> = {
            let mut idle = self.idle.lock().await;
            // Any take or replacement aborts this task while holding the same lock.
            let expiry = tokio::spawn(async move {
                let mut kept_for_commands = false;
                loop {
                    // Reap a disconnected server immediately, even if no turn follows.
                    let closed = timeout_at(expires_at, watch.closed.notified())
                        .await
                        .is_ok();
                    let Some(sessions) = sessions.upgrade() else {
                        return;
                    };
                    let mut idle = sessions.idle.lock().await;
                    let Some(index) = idle.iter().position(|session| session.token == token) else {
                        return;
                    };
                    // A command still running would stop with the process, so it waits.
                    let commands = watch.running();
                    if !closed && commands > 0 && idle[index].process.running() {
                        if !kept_for_commands {
                            DiagnosticEvent::new("codex", "process_kept_for_running_commands")
                                .chat(idle[index].chat)
                                .fact("running_commands", commands)
                                .record();
                            kept_for_commands = true;
                        }
                        expires_at = Instant::now() + IDLE_LIMIT;
                        continue;
                    }
                    let session = idle.remove(index);
                    drop(idle);
                    DiagnosticEvent::new("codex", "process_expired")
                        .chat(session.chat)
                        .record();
                    session.process.close().await;
                    return;
                }
            })
            .abort_handle();
            // Another chat's running command keeps its process; an idle one makes way.
            let (kept, replaced) = idle.drain(..).partition(|previous: &IdleProcess| {
                previous.chat != chat && previous.process.watch.running() > 0
            });
            *idle = kept;
            idle.push(IdleProcess {
                token,
                chat,
                process,
                expiry,
            });
            replaced
        };
        for previous in replaced {
            previous.expiry.abort();
            DiagnosticEvent::new("codex", "process_replaced")
                .chat(previous.chat)
                .fact("by_chat", chat.to_string())
                .record();
            previous.process.close().await;
        }
    }
}
