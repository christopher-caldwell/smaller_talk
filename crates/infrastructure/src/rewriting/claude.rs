use crate::repository::bounded_read;
use smaller_talk_application::{ExecutionError, TextGenerationInput};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub(crate) async fn support(
    executable: &Path,
    managed_policy_paths: &[PathBuf],
) -> Result<(), ExecutionError> {
    if managed_policy_paths.iter().any(|p| p.exists()) {
        return Err(ExecutionError::new(
            "Shortening is unavailable with managed Claude policy files because their hooks cannot be disabled by the app.",
        ));
    }
    let output = timeout(
        Duration::from_secs(6),
        Command::new(executable)
            .arg("--help")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| ExecutionError::new("CLI isolation check timed out"))?
    .map_err(|e| ExecutionError::with_source("Could not check CLI isolation support", e))?;
    let help = String::from_utf8_lossy(&output.stdout);
    let required = [
        "--safe-mode",
        "--tools",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--setting-sources",
        "--system-prompt",
    ];
    if !output.status.success() || required.iter().any(|flag| !help.contains(flag)) {
        return Err(ExecutionError::new(
            "Update Claude Code: this version does not advertise all required text-only isolation controls.",
        ));
    }
    Ok(())
}

pub(crate) async fn generate(
    executable: &Path,
    directory: &Path,
    model: &str,
    input: TextGenerationInput,
) -> Result<String, ExecutionError> {
    let mut command = Command::new(executable);
    command
        .args([
            "-p",
            "--safe-mode",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--setting-sources",
            "",
            "--permission-mode",
            "dontAsk",
            "--max-turns",
            "1",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-chrome",
            "--system-prompt",
        ])
        .arg(input.instructions)
        .arg("--model")
        .arg(model)
        .arg("--settings")
        .arg("{\"disableAllHooks\":true,\"autoMemoryEnabled\":false}")
        .current_dir(directory)
        .env("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| ExecutionError::with_source("Could not start isolated text generation", e))?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let prompt = serde_json::to_vec(&serde_json::json!({"answer":input.text}))
        .map_err(|e| ExecutionError::with_source("Could not encode rewrite input", e))?;
    let write = async move {
        let mut stdin = stdin;
        stdin.write_all(&prompt).await?;
        stdin.shutdown().await
    };
    let (written, stdout, stderr, status) = tokio::join!(
        write,
        bounded_read(stdout, 1024 * 1024),
        bounded_read(stderr, 4096),
        child.wait()
    );
    written.map_err(|e| ExecutionError::with_source("Could not send rewrite input", e))?;
    let (stdout, truncated) =
        stdout.map_err(|e| ExecutionError::with_source("Could not read rewrite output", e))?;
    let _ = stderr
        .map_err(|e| ExecutionError::with_source("Could not drain rewrite diagnostics", e))?;
    let status =
        status.map_err(|e| ExecutionError::with_source("Could not wait for rewrite process", e))?;
    if !status.success() || truncated {
        return Err(ExecutionError::new(
            "Rewrite generation failed or exceeded its output limit. Check CLI sign-in and retry.",
        ));
    }
    let mut verified = false;
    let mut final_text = None;
    for line in stdout.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let frame: serde_json::Value = serde_json::from_slice(line).map_err(|e| {
            ExecutionError::with_source("The rewrite CLI returned invalid output", e)
        })?;
        if frame["type"] == "system" && frame["subtype"] == "init" {
            verified = frame["tools"].as_array().is_some_and(|a| a.is_empty())
                && frame["mcp_servers"]
                    .as_array()
                    .is_some_and(|a| a.is_empty());
        }
        if matches!(
            frame["subtype"].as_str(),
            Some("hook_started" | "hook_response")
        ) || frame["message"]["content"]
            .as_array()
            .is_some_and(|a| a.iter().any(|b| b["type"] == "tool_use"))
        {
            return Err(ExecutionError::new(
                "The CLI did not honor text-only isolation. Shortening was rejected.",
            ));
        }
        if frame["type"] == "result" {
            if frame["is_error"] == true {
                return Err(ExecutionError::new(
                    "The rewrite model could not finish. Check CLI sign-in or model access.",
                ));
            }
            final_text = frame["result"].as_str().map(str::to_owned);
        }
    }
    if !verified {
        return Err(ExecutionError::new(
            "The CLI did not confirm an empty tool and MCP catalog. Shortening was rejected.",
        ));
    }
    final_text
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ExecutionError::new("The rewrite model returned no answer"))
}
