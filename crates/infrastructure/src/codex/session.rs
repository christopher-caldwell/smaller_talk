//! One Codex app-server kept between turns, so a chat's next message skips startup: no new
//! process, no wait for connectors, and the prompt cache Codex's open connection keeps.

use std::{collections::HashMap, sync::Arc, time::Duration};

use serde_json::Value;
use smaller_talk_application::{DiagnosticEvent, ExecutionError};
use tokio::{
    process::{Child, ChildStdin},
    sync::{Mutex, mpsc},
    task::AbortHandle,
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

const IDLE_LIMIT: Duration = Duration::from_secs(120);
/// Codex reads AGENTS.md and its config when a thread opens, so a long-lived process restarts.
const FRESHNESS_LIMIT: Duration = Duration::from_secs(15 * 60);
/// The app-server exits once its input closes; this bounds the wait.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

pub(super) struct CodexProcess {
    pub child: Child,
    pub stdin: ChildStdin,
    pub incoming: mpsc::UnboundedReceiver<Result<Value, ExecutionError>>,
    pub thread_id: String,
    /// What the process was started with: reused only when the next turn's is the same.
    pub startup: Value,
    pub started_at: Instant,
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
        incoming: mpsc::UnboundedReceiver<Result<Value, ExecutionError>>,
        thread_id: String,
        startup: Value,
        next_request: u64,
    ) -> Self {
        Self {
            child,
            stdin,
            incoming,
            thread_id,
            startup,
            started_at: Instant::now(),
            next_request,
        }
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
        drop(self.stdin);
        if timeout(CLOSE_GRACE, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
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
/// idle process across chats, and close it before another process opens its thread.
#[derive(Default)]
pub(crate) struct CodexSessions {
    idle: Mutex<Option<IdleProcess>>,
}

impl std::fmt::Debug for CodexSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CodexSessions")
            .finish_non_exhaustive()
    }
}

impl CodexSessions {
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
            let holds_thread = idle
                .as_ref()
                .is_some_and(|session| thread_id == Some(session.process.thread_id.as_str()));
            if !holds_thread && idle.as_ref().is_none_or(|session| session.chat != chat) {
                return None;
            }
            idle.take()?
        };
        session.expiry.abort();
        let same_thread = thread_id == Some(session.process.thread_id.as_str());
        let same_startup = &session.process.startup == startup;
        let fresh = session.process.started_at.elapsed() < FRESHNESS_LIMIT;
        let running = matches!(session.process.child.try_wait(), Ok(None))
            && session.process.discard_stale_frames();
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
            .record();
        // Closed before the next process opens the same thread.
        session.process.close().await;
        None
    }

    /// Close the idle process holding this thread, before another process changes it.
    pub(super) async fn close_thread(&self, thread_id: &str) {
        let session = {
            let mut idle = self.idle.lock().await;
            match idle.as_ref() {
                Some(session) if session.process.thread_id == thread_id => idle.take(),
                _ => None,
            }
        };
        if let Some(session) = session {
            session.expiry.abort();
            session.process.close().await;
        }
    }

    pub(super) async fn park(self: &Arc<Self>, chat: Uuid, process: CodexProcess) {
        DiagnosticEvent::new("codex", "process_parked")
            .chat(chat)
            .fact("idle_limit_ms", IDLE_LIMIT.as_millis() as u64)
            .record();
        let sessions = Arc::downgrade(self);
        let token = Uuid::new_v4();
        let expires_at = Instant::now() + IDLE_LIMIT;
        let previous = {
            let mut idle = self.idle.lock().await;
            // Any take or replacement aborts this task while holding the same lock.
            let expiry = tokio::spawn(async move {
                sleep_until(expires_at).await;
                let Some(sessions) = sessions.upgrade() else {
                    return;
                };
                let session = {
                    let mut idle = sessions.idle.lock().await;
                    match idle.as_ref() {
                        Some(session) if session.token == token => idle.take(),
                        _ => None,
                    }
                };
                if let Some(session) = session {
                    DiagnosticEvent::new("codex", "process_expired")
                        .chat(session.chat)
                        .record();
                    session.process.close().await;
                }
            })
            .abort_handle();
            idle.replace(IdleProcess {
                token,
                chat,
                process,
                expiry,
            })
        };
        if let Some(previous) = previous {
            previous.expiry.abort();
            DiagnosticEvent::new("codex", "process_replaced")
                .chat(previous.chat)
                .fact("by_chat", chat.to_string())
                .record();
            previous.process.close().await;
        }
    }
}
