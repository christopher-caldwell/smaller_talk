//! Only display measurements supplied by the provider. Turn totals can span many requests.
use serde_json::Value;
use smaller_talk_application::{ExecutionError, ExecutionEvent, UsageUpdate};
use std::{path::Path, time::Duration};
use tokio::sync::mpsc::UnboundedSender;
use tokio::{process::Command, time::timeout};

type Events = UnboundedSender<ExecutionEvent>;

pub(crate) async fn read_cli_report(
    executable: &Path,
    args: &[&str],
    operation: &str,
) -> Result<Value, ExecutionError> {
    let folder = tempfile::tempdir().map_err(|error| {
        ExecutionError::with_source(
            "Could not create a temporary folder for the usage query.",
            error,
        )
    })?;
    let output = timeout(
        Duration::from_secs(25),
        Command::new(executable)
            .args(args)
            .current_dir(folder.path())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| ExecutionError::new(format!("{operation} timed out.")))?
    .map_err(|error| ExecutionError::with_source(format!("Could not run {operation}."), error))?;
    if !output.status.success() {
        return Err(ExecutionError::new(format!(
            "{operation} failed ({}). Check the CLI installation and sign-in.",
            output.status
        )));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| {
        ExecutionError::with_source(format!("{operation} did not return a usage report."), error)
    })
}

pub fn context(events: &Events, used: Option<u64>, capacity: Option<u64>) {
    if let (Some(used), Some(capacity)) = (used, capacity.filter(|c| *c > 0)) {
        let _ = events.send(ExecutionEvent::Usage(UsageUpdate::Context {
            used,
            capacity,
        }));
    }
}

pub(crate) fn window_label(minutes: u64) -> String {
    if minutes.is_multiple_of(1440) {
        format!("{}d", minutes / 1440)
    } else if minutes.is_multiple_of(60) {
        format!("{}h", minutes / 60)
    } else {
        format!("{minutes}m")
    }
}

fn remaining(minutes: Option<u64>, used: Option<f64>, resets_at: &Value) -> Option<UsageUpdate> {
    let window_minutes = minutes.filter(|m| *m > 0)?;
    let used = used.filter(|u| (0.0..=100.0).contains(u))?;
    Some(UsageUpdate::Remaining {
        window_minutes,
        percent: (100.0 - used).round() as u8,
        resets_at: resets_at.as_i64(),
    })
}

fn window(events: &Events, minutes: Option<u64>, used: Option<f64>, resets_at: &Value) {
    if let Some(update) = remaining(minutes, used, resets_at) {
        let _ = events.send(ExecutionEvent::Usage(update));
    }
}

pub(crate) fn codex_windows(limits: &Value) -> impl Iterator<Item = UsageUpdate> {
    ["primary", "secondary"].into_iter().filter_map(|key| {
        let limit = &limits[key];
        remaining(
            limit["windowDurationMins"].as_u64(),
            limit["usedPercent"].as_f64(),
            &limit["resetsAt"],
        )
    })
}

pub fn codex(frame: &Value, events: &Events) {
    let params = &frame["params"];
    match frame["method"].as_str() {
        Some("thread/tokenUsage/updated") => {
            let usage = &params["tokenUsage"];
            context(
                events,
                usage["last"]["totalTokens"].as_u64(),
                usage["modelContextWindow"].as_u64(),
            );
        }
        Some("account/rateLimits/updated") => {
            let limits = &params["rateLimits"];
            if limits["limitId"].as_str().is_some_and(|id| id != "codex") {
                return;
            }
            for update in codex_windows(limits) {
                let _ = events.send(ExecutionEvent::Usage(update));
            }
        }
        _ => {}
    }
}

#[derive(Default)]
pub struct ClaudeUsage {
    last: Option<(String, u64)>,
}
impl ClaudeUsage {
    pub fn observe(&mut self, frame: &Value, events: &Events) {
        if !frame["parent_tool_use_id"].is_null() || !frame["agent_id"].is_null() {
            return;
        }
        match frame["type"].as_str() {
            Some("assistant") => {
                let message = &frame["message"];
                let usage = &message["usage"];
                self.last = message["model"]
                    .as_str()
                    .zip(usage["input_tokens"].as_u64())
                    .map(|(model, input)| {
                        let used = [
                            "cache_creation_input_tokens",
                            "cache_read_input_tokens",
                            "output_tokens",
                        ]
                        .iter()
                        .fold(input, |n, key| {
                            n.saturating_add(usage[*key].as_u64().unwrap_or_default())
                        });
                        (model.to_owned(), used)
                    });
            }
            Some("result") => {
                if let Some((model, used)) = self.last.take() {
                    context(
                        events,
                        Some(used),
                        frame["modelUsage"][model]["contextWindow"].as_u64(),
                    );
                }
            }
            Some("rate_limit_event") => {
                let info = &frame["rate_limit_info"];
                let minutes = match info["rateLimitType"].as_str() {
                    Some("five_hour") => 300,
                    Some("seven_day") => 10080,
                    _ => return,
                };
                window(
                    events,
                    Some(minutes),
                    info["utilization"].as_f64().map(|u| u * 100.),
                    &info["resetsAt"],
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn codex_uses_last_request_and_both_windows() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        codex(
            &json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"last":{"totalTokens":15},"total":{"totalTokens":900},"modelContextWindow":100}}}),
            &tx,
        );
        codex(
            &json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":42,"windowDurationMins":300},"secondary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":123}}}}),
            &tx,
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            ExecutionEvent::Usage(UsageUpdate::Context {
                used: 15,
                capacity: 100
            })
        );
        for (window_minutes, percent, resets_at) in [(300, 58, None), (10080, 0, Some(123))] {
            assert_eq!(
                rx.try_recv().unwrap(),
                ExecutionEvent::Usage(UsageUpdate::Remaining {
                    window_minutes,
                    percent,
                    resets_at
                })
            );
        }
        context(&tx, Some(8), Some(0));
        context(&tx, None, Some(100));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn claude_matches_parent_model_and_counts_cache_once() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut usage = ClaudeUsage::default();
        usage.observe(&json!({"type":"assistant","message":{"model":"a","usage":{"input_tokens":2,"cache_read_input_tokens":10,"cache_creation_input_tokens":5,"output_tokens":3}}}),&tx);
        usage.observe(
            &json!({"type":"assistant","parent_tool_use_id":"child","message":{"model":"b"}}),
            &tx,
        );
        usage.observe(
            &json!({"type":"result","modelUsage":{"a":{"contextWindow":500,"inputTokens":1000}}}),
            &tx,
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            ExecutionEvent::Usage(UsageUpdate::Context {
                used: 20,
                capacity: 500
            })
        );
        usage.observe(&json!({"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","utilization":0.25}}),&tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(ExecutionEvent::Usage(UsageUpdate::Remaining {
                percent: 75,
                ..
            }))
        ));
    }
}
