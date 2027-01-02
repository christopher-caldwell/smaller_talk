use super::{ClaudeAdapter, read, write};
use serde_json::json;
use smaller_talk_application::{ExecutionError, ProviderUsage};
use std::{process::Stdio, time::Duration};
use tokio::{io::BufReader, process::Command, time::timeout};

impl ClaudeAdapter {
    pub(super) async fn account_usage(&self) -> Result<ProviderUsage, ExecutionError> {
        timeout(Duration::from_secs(25), self.read_usage())
            .await
            .map_err(|_| ExecutionError::new("Claude Code usage timed out."))?
    }

    async fn read_usage(&self) -> Result<ProviderUsage, ExecutionError> {
        let folder = tempfile::tempdir().map_err(|error| {
            ExecutionError::with_source("Could not create a folder for Claude Code usage.", error)
        })?;
        let mut child = Command::new(self.executable())
            .args([
                "-p",
                "--safe-mode",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
                "--setting-sources",
                "",
                "--tools",
                "",
                "--strict-mcp-config",
                "--mcp-config",
                r#"{"mcpServers":{}}"#,
                "--settings",
                r#"{"disableAllHooks":true,"autoMemoryEnabled":false}"#,
            ])
            .current_dir(folder.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                ExecutionError::with_source("Could not start Claude Code usage.", error)
            })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ExecutionError::new("Claude stdin is unavailable."))?;
        let mut stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| ExecutionError::new("Claude stdout is unavailable."))?,
        );
        let initialized = Self::initialize(&mut stdin, &mut stdout).await?;
        let supported = initialized["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|command| command["name"] == "usage" && command["builtin"] == true);
        if !supported {
            return Ok(ProviderUsage::LastReported {
                refresh_hint: "For fresh account usage, run /usage in the Claude Code terminal.",
            });
        }
        // Only use the command the headless process advertised as a built-in.
        write(
            &mut stdin,
            &json!({
                "type": "user",
                "session_id": "",
                "parent_tool_use_id": null,
                "message": {"role": "user", "content": "/usage"},
            }),
        )
        .await?;
        loop {
            let frame = read(&mut stdout).await?;
            match frame["type"].as_str() {
                Some("result") => {
                    if frame["local_command"] == "usage"
                        && frame["num_turns"] == 0
                        && frame["is_error"] == false
                        && let Some(report) = frame["result"]
                            .as_str()
                            .filter(|text| !text.trim().is_empty())
                    {
                        return Ok(ProviderUsage::Report(report.trim().to_owned()));
                    }
                    break;
                }
                Some("control_request") => break,
                Some("assistant") if frame["local_command_run"]["command"] != "usage" => break,
                _ => {}
            }
        }
        Err(ExecutionError::new(
            "Claude Code did not return a local usage report.",
        ))
    }
}
