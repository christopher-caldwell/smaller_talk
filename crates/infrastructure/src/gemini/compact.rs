//! The headless CLI reports checkpoint completion that Antigravity ACP 1.6.7 omits.
use crate::live_processes::LiveProcesses;
use serde_json::Value;
use smaller_talk_application::{CompactionOutcome, DiagnosticEvent, ExecutionError};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};
use uuid::Uuid;

pub(super) async fn run(
    executable: &Path,
    workspace: &Path,
    chat: Uuid,
    session: &str,
    model: &str,
    effort: Option<&str>,
    live: &LiveProcesses,
) -> Result<CompactionOutcome, ExecutionError> {
    let mut command = Command::new(executable);
    command
        .current_dir(workspace)
        .arg("--conversation")
        .arg(session)
        .arg("--model")
        .arg(model)
        // The user explicitly invoked a native command. Keep it native even if print mode
        // has slash expansion disabled in the CLI's saved preferences.
        .args(["--settings", r#"{"disableSlashCommands":false}"#])
        .args(["--output-format", "stream-json", "--print", "/compact"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(effort) = effort {
        command.arg("--effort").arg(effort);
    }

    let mut child = command
        .spawn()
        .map_err(|e| ExecutionError::with_source("Could not start Antigravity compaction", e))?;
    let mut event = DiagnosticEvent::new("gemini", "compaction_spawned");
    event.chat = Some(chat);
    live.watch(&mut child, event)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecutionError::new("Antigravity compaction did not open stdout."))?;
    let mut lines = BufReader::new(stdout).lines();
    timeout(Duration::from_secs(600), async {
        let mut progress = Checkpoint::default();
        while let Some(line) = lines
            .next_line()
            .await
            .map_err(|e| ExecutionError::with_source("Could not read Antigravity compaction", e))?
        {
            let event = serde_json::from_str(&line).map_err(|e| {
                ExecutionError::with_source("Invalid Antigravity compaction event", e)
            })?;
            progress.observe(&event, session, model)?;
        }
        let status = child.wait().await.map_err(|e| {
            ExecutionError::with_source("Could not wait for Antigravity compaction", e)
        })?;
        if !status.success() {
            return Err(ExecutionError::new(format!(
                "Antigravity compaction exited with {status}."
            )));
        }
        progress.finish()
    })
    .await
    .map_err(|_| {
        ExecutionError::new(
            "Antigravity compaction timed out. Review the session before trying again.",
        )
    })?
}

#[derive(Default)]
struct Checkpoint {
    initialized: bool,
    completed: bool,
    result: Option<CompactionOutcome>,
}

impl Checkpoint {
    fn observe(&mut self, event: &Value, session: &str, model: &str) -> Result<(), ExecutionError> {
        match event["event"].as_str() {
            Some("init") => {
                if event["conversation_id"] != session || event["init"]["model"] != model {
                    return Err(ExecutionError::new(
                        "Antigravity compaction opened a different session or model.",
                    ));
                }
                let native_compact =
                    event["init"]["expanded_commands"]
                        .as_array()
                        .is_some_and(|commands| {
                            commands.iter().any(|command| {
                                command["name"] == "compact" && command["type"] == "system"
                            })
                        });
                if !native_compact {
                    return Err(ExecutionError::new(
                        "Antigravity did not recognize its native compaction command.",
                    ));
                }
                self.initialized = true;
            }
            Some("step_update") if event["step_update"]["step_type"] == "checkpoint" => {
                let step = &event["step_update"];
                if step["conversation_id"] != session {
                    return Err(ExecutionError::new(
                        "Antigravity reported a checkpoint for a different session.",
                    ));
                }
                match step["state"].as_str() {
                    Some("DONE") => self.completed = true,
                    Some("ERROR" | "FAILED" | "CANCELLED") => {
                        return Err(ExecutionError::new(
                            "Antigravity could not finish the checkpoint.",
                        ));
                    }
                    _ => {}
                }
            }
            Some("result") => {
                let result = &event["result"];
                if result["conversation_id"] != session || result["status"] != "SUCCESS" {
                    return Err(ExecutionError::new(
                        "Antigravity did not finish compaction successfully for this session.",
                    ));
                }
                self.result = if self.completed {
                    Some(CompactionOutcome::Compacted)
                } else if result["response"]
                    .as_str()
                    .is_some_and(|text| text.trim() == "Nothing to compact yet.")
                {
                    Some(CompactionOutcome::NothingToCompact(
                        "Nothing to compact yet.".into(),
                    ))
                } else {
                    None
                };
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<CompactionOutcome, ExecutionError> {
        self.result.filter(|_| self.initialized).ok_or_else(|| {
            ExecutionError::new("Antigravity did not confirm that it wrote a checkpoint.")
        })
    }
}
