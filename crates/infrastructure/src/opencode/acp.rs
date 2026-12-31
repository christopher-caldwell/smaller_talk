//! One `opencode acp` process: newline-delimited JSON-RPC over its stdin and stdout.
use crate::live_processes::{LiveProcesses, ask_to_stop};
use serde_json::{Value, json};
use smaller_talk_application::{DiagnosticEvent, ExecutionError};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc,
    time::timeout,
};
use uuid::Uuid;

/// Covers a cold start of the CLI's private server.
const REPLY_LIMIT: Duration = Duration::from_secs(60);
/// The process exits once its input closes; this bounds the wait before it is killed.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

pub(super) struct Acp {
    child: Option<Child>,
    _config_file: Option<tempfile::NamedTempFile>,
    stdin: Option<ChildStdin>,
    frames: mpsc::UnboundedReceiver<Result<Value, ExecutionError>>,
    next_id: u64,
    pub accepts_images: bool,
    /// The names and descriptions of the last `available_commands_update`.
    pub commands: Vec<(String, String)>,
}

impl Acp {
    /// Start the process and complete the protocol handshake.
    pub async fn start(
        mut command: Command,
        directory: &Path,
        live: &LiveProcesses,
        chat: Option<Uuid>,
        config_file: Option<tempfile::NamedTempFile>,
    ) -> Result<Self, ExecutionError> {
        command
            .arg("acp")
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|e| ExecutionError::with_source("Could not start OpenCode", e))?;
        let mut spawned = DiagnosticEvent::new("opencode", "process_spawned");
        spawned.chat = chat;
        live.watch(&mut child, spawned)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ExecutionError::new("OpenCode did not open stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ExecutionError::new("OpenCode did not open stdout"))?;
        let (sender, frames) = mpsc::unbounded_channel();
        // A dedicated reader never cancels a read midway through a frame.
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                let frame = match lines.next_line().await {
                    Ok(Some(line)) => serde_json::from_str(&line)
                        .map_err(|e| ExecutionError::with_source("OpenCode sent invalid JSON", e)),
                    Ok(None) => break,
                    Err(e) => Err(ExecutionError::with_source("Could not read OpenCode", e)),
                };
                let failed = frame.is_err();
                if sender.send(frame).is_err() || failed {
                    break;
                }
            }
        });
        let mut acp = Self {
            child: Some(child),
            _config_file: config_file,
            stdin: Some(stdin),
            frames,
            next_id: 0,
            accepts_images: false,
            commands: Vec::new(),
        };
        let reply = acp
            .call(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {
                    "session": {"compaction": {}},
                    "elicitation": {"form": {}},
                }}),
            )
            .await?;
        if reply["protocolVersion"] != 1 {
            return Err(ExecutionError::new(
                "This OpenCode version speaks an unsupported protocol. Update Smaller Talk or OpenCode.",
            ));
        }
        acp.accepts_images = reply["agentCapabilities"]["promptCapabilities"]["image"] == true;
        Ok(acp)
    }

    async fn write(&mut self, message: Value) -> Result<(), ExecutionError> {
        let stdin = self.stdin.as_mut().expect("open until dropped");
        let mut bytes = message.to_string().into_bytes();
        bytes.push(b'\n');
        stdin
            .write_all(&bytes)
            .await
            .map_err(|e| ExecutionError::with_source("Could not write to OpenCode", e))?;
        stdin
            .flush()
            .await
            .map_err(|e| ExecutionError::with_source("Could not write to OpenCode", e))
    }

    /// Send a request and return its id; the reply arrives in `frames`.
    pub async fn send(&mut self, method: &str, params: Value) -> Result<u64, ExecutionError> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    pub async fn respond(&mut self, id: &Value, result: Value) -> Result<(), ExecutionError> {
        self.write(json!({"jsonrpc": "2.0", "id": id, "result": result}))
            .await
    }

    pub async fn refuse(&mut self, id: &Value) -> Result<(), ExecutionError> {
        self.write(json!({"jsonrpc": "2.0", "id": id, "error": {
            "code": -32601, "message": "This request is not supported"
        }}))
        .await
    }

    /// Keep the command list from any frame that carries it.
    pub fn observe(&mut self, frame: &Value) {
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == "available_commands_update" {
            self.commands = update["availableCommands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    Some((
                        c["name"].as_str()?.to_owned(),
                        c["description"].as_str().unwrap_or_default().to_owned(),
                    ))
                })
                .collect();
        }
    }

    pub async fn next(&mut self) -> Result<Value, ExecutionError> {
        let frame =
            self.frames.recv().await.ok_or_else(|| {
                ExecutionError::new("OpenCode closed before the request finished")
            })??;
        self.observe(&frame);
        Ok(frame)
    }

    /// A setup request whose reply is waited for; notifications meanwhile are only observed.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, ExecutionError> {
        let mut frame = self.call_frame(method, params).await?;
        if frame.get("error").is_some() {
            return Err(rpc_error(&frame));
        }
        Ok(frame["result"].take())
    }

    /// A rejected option still has a reply. A transport failure ends discovery.
    pub(super) async fn call_frame(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, ExecutionError> {
        let id = self.send(method, params).await?;
        timeout(REPLY_LIMIT, async {
            loop {
                let frame = self.next().await?;
                if frame.get("method").is_some() {
                    if let Some(request) = frame.get("id") {
                        self.refuse(request).await?;
                    }
                } else if frame["id"] == id {
                    return Ok(frame);
                }
            }
        })
        .await
        .map_err(|_| ExecutionError::new(format!("OpenCode did not answer {method} in time")))?
    }
}

/// The CLI's own wording, which tells the user what to fix.
pub(super) fn rpc_error(frame: &Value) -> ExecutionError {
    let message = frame["error"]["message"]
        .as_str()
        .unwrap_or("an unspecified error");
    ExecutionError::new(format!("OpenCode: {message}"))
}

/// Ends the process however the operation ended, including when it was stopped.
impl Drop for Acp {
    fn drop(&mut self) {
        self.stdin = None;
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Some(pid) = child.id() {
            ask_to_stop(pid);
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if timeout(CLOSE_GRACE, child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            });
        }
    }
}
