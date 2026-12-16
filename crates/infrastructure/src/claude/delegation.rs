//! Reads Claude Code's subagents as delegated runs, and decides when a turn that started
//! some may end.
//!
//! A run is named by the id of the `Agent` call that started it; Claude repeats that id as
//! `tool_use_id` on the `task_*` system frames and as `parent_tool_use_id` on the subagent's
//! own frames. The mapping follows `docs/delegation-provider-signals.md` (stage 3).

use std::collections::HashSet;

use serde_json::Value;
use smaller_talk_domain::{DelegationChange, DelegationOutcome, DelegationUsage};

/// The label shown when the agent gave the work no description.
const UNNAMED: &str = "Delegated task";

/// Changes carried by one frame. A subagent's own `Agent` calls count too: nested runs are
/// listed beside the others.
pub(super) fn delegation_changes(frame: &Value) -> Vec<DelegationChange> {
    match (frame["type"].as_str(), frame["subtype"].as_str()) {
        (Some("assistant"), _) => frame["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_use" && is_agent_tool(&b["name"]))
            .filter_map(agent_call)
            .collect(),
        (Some("user"), _) => agent_result(frame),
        // Background shell commands and monitors are tasks too, but not delegated work.
        (Some("system"), Some("task_started")) => {
            let Some(id) = run_id(frame).filter(|_| is_agent_task(frame)) else {
                return Vec::new();
            };
            vec![DelegationChange::Started {
                id,
                label: text(&frame["description"]).unwrap_or(UNNAMED).to_owned(),
                model: None,
            }]
        }
        (Some("system"), Some("task_progress")) => run_id(frame)
            .map(|id| DelegationChange::Progress {
                id,
                usage: usage(&frame["usage"]),
            })
            .into_iter()
            .collect(),
        (Some("system"), Some("task_notification")) => {
            let (Some(id), Some(outcome)) = (run_id(frame), outcome(&frame["status"])) else {
                return Vec::new();
            };
            // The summary is the report only when Claude says so; otherwise it may be a
            // description or interim text, and the report arrives elsewhere.
            let report = if frame["summary_is_report"] == true {
                text(&frame["summary"])
            } else {
                text(&frame["handback_report"])
            };
            vec![DelegationChange::Finished {
                id,
                outcome,
                report: report.map(str::to_owned),
                usage: usage(&frame["usage"]),
            }]
        }
        _ => Vec::new(),
    }
}

fn is_agent_task(frame: &Value) -> bool {
    frame["task_type"].is_null() || frame["task_type"] == "local_agent"
}

fn is_agent_tool(name: &Value) -> bool {
    // "Task" is the tool's earlier name, still advertised beside "Agent".
    matches!(name.as_str(), Some("Agent" | "Task"))
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn run_id(frame: &Value) -> Option<String> {
    text(&frame["tool_use_id"]).map(str::to_owned)
}

fn outcome(status: &Value) -> Option<DelegationOutcome> {
    match status.as_str()? {
        "completed" => Some(DelegationOutcome::Completed),
        "failed" => Some(DelegationOutcome::Failed),
        "stopped" | "killed" => Some(DelegationOutcome::Stopped),
        _ => None,
    }
}

fn usage(value: &Value) -> DelegationUsage {
    DelegationUsage {
        tokens: value["total_tokens"].as_u64(),
        tool_calls: value["tool_uses"].as_u64(),
        duration_ms: value["duration_ms"].as_u64(),
    }
}

fn agent_call(block: &Value) -> Option<DelegationChange> {
    let input = &block["input"];
    Some(DelegationChange::Started {
        id: text(&block["id"])?.to_owned(),
        label: text(&input["description"])
            .or_else(|| text(&input["subagent_type"]))
            .unwrap_or(UNNAMED)
            .to_owned(),
        model: text(&input["model"]).map(str::to_owned),
    })
}

/// The `Agent` call's result: the model used and, for a run the agent waited for, its report.
/// A background run's result arrives at launch and carries only the model. A call that fails
/// before any subagent exists (an unknown agent type, a refused permission) answers with an
/// error result instead; that ends the run as failed, with Claude's error as its report.
///
/// Any tool's error result reads as a failed run here; [`TurnRuns::observe`] keeps only those
/// answering a call that started a run.
fn agent_result(frame: &Value) -> Vec<DelegationChange> {
    let Some(id) = result_id(frame) else {
        return Vec::new();
    };
    let block = frame["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["type"] == "tool_result");
    if let Some(block) = block.filter(|b| b["is_error"] == true) {
        let content = &block["content"];
        let report = content.as_str().map(str::to_owned).unwrap_or_else(|| {
            content
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        let report = report
            .trim()
            .trim_start_matches("<tool_use_error>")
            .trim_end_matches("</tool_use_error>")
            .trim();
        return vec![DelegationChange::Finished {
            id: id.to_owned(),
            outcome: DelegationOutcome::Failed,
            report: (!report.is_empty()).then(|| report.to_owned()),
            usage: DelegationUsage::default(),
        }];
    }
    let result = &frame["tool_use_result"];
    if result["agentId"].is_null() {
        return Vec::new();
    }
    let mut changes = Vec::new();
    if let Some(model) = text(&result["resolvedModel"]) {
        changes.push(DelegationChange::ModelResolved {
            id: id.to_owned(),
            model: model.to_owned(),
        });
    }
    if result["status"] == "completed" {
        changes.push(DelegationChange::Finished {
            id: id.to_owned(),
            outcome: DelegationOutcome::Completed,
            report: hand_back(result),
            usage: DelegationUsage {
                tokens: result["totalTokens"].as_u64(),
                tool_calls: result["totalToolUseCount"].as_u64(),
                duration_ms: result["totalDurationMs"].as_u64(),
            },
        });
    }
    changes
}

/// The call a tool result answers.
fn result_id(frame: &Value) -> Option<&str> {
    frame["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["type"] == "tool_result")
        .and_then(|b| text(&b["tool_use_id"]))
}

/// The subagent's own words from a result's content: Claude puts its notes before them
/// (`harnessNoteCount` blocks) and after them (`harnessTailCount` blocks).
fn hand_back(result: &Value) -> Option<String> {
    let blocks = result["content"].as_array()?;
    let skip = result["harnessNoteCount"].as_u64().unwrap_or(0) as usize;
    let tail = result["harnessTailCount"].as_u64().unwrap_or(0) as usize;
    let end = blocks.len().checked_sub(tail)?;
    let report = blocks
        .get(skip..end)?
        .iter()
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (!report.trim().is_empty()).then_some(report)
}

/// Whether a `result` closes a turn Claude started by itself to deliver a background task's
/// end (a follow-up), rather than answering a message.
pub(super) fn closes_follow_up(frame: &Value) -> bool {
    frame["type"] == "result" && frame["origin"]["kind"] == "task-notification"
}

/// What a turn has seen of its runs, to tell whether it may end at a `result`.
///
/// Each end of a background run the main conversation launched (`task_notification`) is
/// queued for the main agent. If a turn is between tool calls it takes the end in at once
/// (a `user` frame with `origin.kind` `task-notification`); otherwise Claude delivers each
/// queued end in a follow-up turn of its own, announced by `system/init` and closed by a
/// `result` with that origin. Ends queued together still get one follow-up each, but the
/// first delivers them all and the rest end at once with nothing to do (`num_turns` 0). A
/// run can also wake again: its own background commands, listed with the run as their parent,
/// start it anew when they finish. The turn stays open while a run is going or still has
/// background work, or while follow-ups are still owed.
#[derive(Default)]
pub(super) struct TurnRuns {
    started: HashSet<String>,
    running: HashSet<String>,
    /// Runs the main conversation launched in the background; their ends start follow-ups.
    background: HashSet<String>,
    /// The latest list of background work includes a run or work a run started.
    delegated_work: bool,
    /// Ends queued for the main agent and neither taken in nor delivered by a follow-up yet.
    follow_ups_owed: usize,
}

impl TurnRuns {
    /// Takes in one frame and the changes [`delegation_changes`] read from it, and returns
    /// those that concern runs this turn started.
    pub(super) fn observe(
        &mut self,
        frame: &Value,
        mut changes: Vec<DelegationChange>,
    ) -> Vec<DelegationChange> {
        match (frame["type"].as_str(), frame["subtype"].as_str()) {
            (Some("system"), Some("task_started"))
                if frame["is_backgrounded"] == true
                    && is_agent_task(frame)
                    && frame["owned_by_subagent"] != true =>
            {
                self.background.extend(run_id(frame));
            }
            (Some("user"), _) if frame["tool_use_result"]["isAsync"] == true => {
                self.background.extend(result_id(frame).map(str::to_owned));
            }
            (Some("user"), _)
                if frame["origin"]["kind"] == "task-notification"
                    && frame["parent_tool_use_id"].is_null() =>
            {
                // The running turn took an end in itself; no follow-up will come for it.
                if notified_run(frame).is_some_and(|id| self.background.contains(id)) {
                    self.follow_ups_owed = self.follow_ups_owed.saturating_sub(1);
                }
            }
            (Some("system"), Some("background_tasks_changed")) => {
                self.delegated_work = frame["tasks"].as_array().into_iter().flatten().any(|task| {
                    task["task_type"] == "local_agent" || !task["parent_task_id"].is_null()
                });
            }
            _ => {}
        }
        changes.retain(|change| {
            match change {
                DelegationChange::Started { id, .. } => {
                    // Repeated starts may rename a run, but must never reopen it.
                    if self.started.insert(id.clone()) {
                        self.running.insert(id.clone());
                    }
                }
                // Changes for work that never started a run, such as another tool's error or
                // a shell command's end, are not about runs.
                change if !self.started.contains(change.id()) => return false,
                DelegationChange::Finished { id, .. } => {
                    self.running.remove(id);
                    if self.background.contains(id) && frame["subtype"] == "task_notification" {
                        self.follow_ups_owed += 1;
                    }
                }
                _ => {}
            }
            true
        });
        changes
    }

    /// A follow-up turn ended: one queued end was delivered.
    pub(super) fn follow_up_ended(&mut self) {
        self.follow_ups_owed = self.follow_ups_owed.saturating_sub(1);
    }

    /// A run is still going, or work it started is.
    pub(super) fn running(&self) -> bool {
        !self.running.is_empty() || self.delegated_work
    }

    /// A background run's end is still to be delivered; Claude will start a follow-up for it.
    pub(super) fn follow_up_owed(&self) -> bool {
        self.follow_ups_owed > 0
    }
}

/// The run whose end a taken-in notification reports: its `<tool-use-id>`.
fn notified_run(frame: &Value) -> Option<&str> {
    let content = frame["message"]["content"].as_str()?;
    let start = content.find("<tool-use-id>")? + "<tool-use-id>".len();
    let length = content[start..].find("</tool-use-id>")?;
    Some(&content[start..start + length])
}

#[cfg(test)]
mod tests {
    use super::super::inputs::Inputs;
    use super::*;
    use serde_json::json;

    const FOREGROUND: &str =
        include_str!("../../tests/fixtures/delegation/claude-foreground.jsonl");
    const BACKGROUND: &str =
        include_str!("../../tests/fixtures/delegation/claude-background.jsonl");
    const TWO_BACKGROUND: &str =
        include_str!("../../tests/fixtures/delegation/claude-background-two.jsonl");
    const FAILED: &str = include_str!("../../tests/fixtures/delegation/claude-agent-failed.jsonl");
    const ENDS_BEFORE_RESULT: &str =
        include_str!("../../tests/fixtures/delegation/claude-background-ends-before-result.jsonl");
    const TAKEN_IN: &str =
        include_str!("../../tests/fixtures/delegation/claude-background-taken-in.jsonl");
    const STEER_BACKGROUND: &str =
        include_str!("../../tests/fixtures/delegation/claude-steer-background.jsonl");

    fn frames(fixture: &str) -> Vec<Value> {
        fixture
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Every change in the fixture, with the 1-based line it came from.
    fn changes(fixture: &str) -> Vec<(usize, DelegationChange)> {
        frames(fixture)
            .iter()
            .enumerate()
            .flat_map(|(index, frame)| {
                delegation_changes(frame)
                    .into_iter()
                    .map(move |change| (index + 1, change))
            })
            .collect()
    }

    fn usage(tokens: u64, tool_calls: u64, duration_ms: u64) -> DelegationUsage {
        DelegationUsage {
            tokens: Some(tokens),
            tool_calls: Some(tool_calls),
            duration_ms: Some(duration_ms),
        }
    }

    #[test]
    fn a_foreground_run_reports_through_its_result() {
        let id = "toolu_016D5U6thvu1LgTCLugwbSva".to_owned();
        let started = || DelegationChange::Started {
            id: id.clone(),
            label: "Read hello.txt first line".into(),
            model: None,
        };
        assert_eq!(
            changes(FOREGROUND),
            [
                (5, started()),
                (7, started()),
                (
                    11,
                    DelegationChange::Progress {
                        id: id.clone(),
                        usage: usage(24923, 1, 970),
                    }
                ),
                // Ended, but this summary is not flagged as the report.
                (
                    15,
                    DelegationChange::Finished {
                        id: id.clone(),
                        outcome: DelegationOutcome::Completed,
                        report: None,
                        usage: usage(27527, 1, 1533),
                    }
                ),
                (
                    16,
                    DelegationChange::ModelResolved {
                        id: id.clone(),
                        model: "claude-haiku-5-5".into(),
                    }
                ),
                // The report without Claude's note before it.
                (
                    16,
                    DelegationChange::Finished {
                        id: id.clone(),
                        outcome: DelegationOutcome::Completed,
                        report: Some("alpha line one".into()),
                        usage: usage(27527, 1, 1535),
                    }
                ),
            ]
        );
    }

    #[test]
    fn a_background_run_reports_through_its_notification() {
        let id = "toolu_01Q4L3nnvvYjXbovPH3uGAzi".to_owned();
        let found = changes(BACKGROUND);
        assert_eq!(
            found[0],
            (
                5,
                DelegationChange::Started {
                    id: id.clone(),
                    label: "Read hello and other files".into(),
                    model: Some("haiku".into()),
                }
            )
        );
        // Launching returns at once with the model, and no end.
        assert!(found.contains(&(
            9,
            DelegationChange::ModelResolved {
                id: id.clone(),
                model: "claude-haiku-5-5".into(),
            }
        )));
        assert!(
            !found
                .iter()
                .any(|(line, c)| *line < 40 && matches!(c, DelegationChange::Finished { .. }))
        );
        assert_eq!(
            found.last().unwrap(),
            &(
                40,
                DelegationChange::Finished {
                    id,
                    outcome: DelegationOutcome::Completed,
                    report: Some("alpha line one\ngamma line one\nDONE".into()),
                    usage: usage(26245, 2, 2807),
                }
            )
        );
    }

    /// The 1-based lines of `fixture`'s `result` frames at which the turn may end, read as the
    /// adapter reads them: every message the fixture shows queued counts as written, and a
    /// result answering none of them while the turn waits closes a follow-up.
    fn turn_ends(fixture: &str) -> Vec<usize> {
        let frames = frames(fixture);
        let mut runs = TurnRuns::default();
        let mut inputs = Inputs::default();
        if !frames.iter().any(|f| f["type"] == "command_lifecycle") {
            inputs.wrote("first");
        }
        let mut waiting = false;
        let mut ends = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            if frame["type"] == "command_lifecycle" && frame["state"] == "queued" {
                inputs.wrote(frame["command_uuid"].as_str().unwrap());
            }
            inputs.observe(frame);
            runs.observe(frame, delegation_changes(frame));
            if frame["type"] == "result" {
                let answered = inputs.result(frame);
                if closes_follow_up(frame) || (!answered && waiting) {
                    runs.follow_up_ended();
                }
                if inputs.done() {
                    match runs.running() || runs.follow_up_owed() {
                        true => waiting = true,
                        false => ends.push(index + 1),
                    }
                }
            }
        }
        ends
    }

    #[test]
    fn a_turn_ends_once_its_runs_and_their_follow_ups_are_done() {
        // The foreground run ends inside the turn.
        assert_eq!(turn_ends(FOREGROUND), [30]);
        // The first result (line 30) comes while the run is going; the follow-up's does not.
        assert_eq!(turn_ends(BACKGROUND), [51]);
        // Two runs, two follow-ups: the first run ended just before the turn's own result
        // (line 43, result at 53), the second during the first follow-up (57, after 54).
        assert_eq!(turn_ends(TWO_BACKGROUND), [86]);
        // A call that never launched a run does not hold the turn.
        assert_eq!(turn_ends(FAILED), [29]);
        // A message written while the run goes gets its own turn (result at 50); the run's
        // first notice (72) is interim, and its own shell commands wake it again (120), so
        // only the second follow-up's result ends the turn.
        assert_eq!(turn_ends(STEER_BACKGROUND), [140]);
        // Both runs ended before the turn's result (33, 38; result at 117): two follow-ups
        // are owed. The first ends at once with nothing to do (120); the second relays both.
        assert_eq!(turn_ends(ENDS_BEFORE_RESULT), [134]);
        // Both ends were taken into the running turn (47, 48): no follow-up comes.
        assert_eq!(turn_ends(TAKEN_IN), [64]);
    }

    /// As captured with an unknown agent type: no task starts, and the call's result is an
    /// error.
    #[test]
    fn a_call_that_launches_nothing_ends_its_run_as_failed() {
        let id = "toolu_01JsX58kRTEwYGHA1SjBTCtj".to_owned();
        assert_eq!(
            changes(FAILED),
            [
                (
                    7,
                    DelegationChange::Started {
                        id: id.clone(),
                        label: "Read hello.txt file".into(),
                        model: None,
                    }
                ),
                (
                    9,
                    DelegationChange::Finished {
                        id: id.clone(),
                        outcome: DelegationOutcome::Failed,
                        report: Some(
                            "Agent type 'no-such-agent-type' not found. Available agents: \
                             claude, Explore, general-purpose, Plan, statusline-setup, web-fetch"
                                .into()
                        ),
                        usage: DelegationUsage::default(),
                    }
                ),
            ]
        );
    }

    #[test]
    fn a_repeated_start_after_the_end_does_not_keep_the_turn_open() {
        let mut runs = TurnRuns::default();
        let start = json!({"type":"system", "subtype":"task_started", "tool_use_id":"a"});
        let end = json!({"type":"system", "subtype":"task_notification", "tool_use_id":"a", "status":"completed"});
        runs.observe(&start, delegation_changes(&start));
        assert!(runs.running());
        runs.observe(&end, delegation_changes(&end));
        assert_eq!(runs.observe(&start, delegation_changes(&start)).len(), 1);
        assert!(!runs.running());
    }

    /// Another tool's error, or a shell task, is not a run's end or start.
    #[test]
    fn only_runs_the_turn_started_are_kept() {
        let mut runs = TurnRuns::default();
        let error = json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "tool_use_id": "bash-call", "content": "<tool_use_error>No</tool_use_error>",
            "is_error": true}]}});
        assert_eq!(delegation_changes(&error).len(), 1);
        assert!(runs.observe(&error, delegation_changes(&error)).is_empty());
        let shell = json!({"type": "system", "subtype": "task_started", "task_id": "b",
            "tool_use_id": "bash-call", "task_type": "local_bash", "is_backgrounded": true});
        assert!(delegation_changes(&shell).is_empty());
        runs.observe(&shell, delegation_changes(&shell));
        assert!(!runs.running());
        // Shell work a run started keeps the turn open; the main conversation's own does not.
        let listed = |tasks: Value| {
            json!({"type": "system", "subtype":
            "background_tasks_changed", "tasks": tasks})
        };
        let own = listed(json!([{"task_id": "b", "task_type": "local_bash"}]));
        runs.observe(&own, Vec::new());
        assert!(!runs.running());
        let a_runs = listed(json!([{"task_id": "c", "task_type": "local_bash",
            "parent_task_id": "a"}]));
        runs.observe(&a_runs, Vec::new());
        assert!(runs.running());
    }

    #[test]
    fn subagent_text_and_other_tools_are_not_runs() {
        let child = json!({"type": "assistant", "parent_tool_use_id": "agent-call",
        "message": {"content": [
            {"type": "text", "text": "Reading."},
            {"type": "tool_use", "id": "r", "name": "Read", "input": {}},
        ]}});
        assert!(delegation_changes(&child).is_empty());
        let other = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "r", "content": "file"}]},
            "tool_use_result": {"status": "completed"}});
        assert!(delegation_changes(&other).is_empty());
        // A nested run is a run of the chat's too.
        let nested = json!({"type": "assistant", "parent_tool_use_id": "agent-call",
            "message": {"content": [{"type": "tool_use", "id": "n", "name": "Agent",
                "input": {"prompt": "p"}}]}});
        assert_eq!(
            delegation_changes(&nested),
            [DelegationChange::Started {
                id: "n".into(),
                label: UNNAMED.into(),
                model: None,
            }]
        );
    }

    /// Built from the CLI's schema for `task_notification`; no failed or stopped run has
    /// been captured live.
    #[test]
    fn failed_and_stopped_notifications_follow_the_schema() {
        let notification = |status: &str, extra: Value| {
            let mut frame = json!({"type": "system", "subtype": "task_notification",
                "task_id": "t", "tool_use_id": "call", "status": status,
                "output_file": "/tmp/out", "summary": "Interim text"});
            frame
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().cloned().unwrap_or_default());
            delegation_changes(&frame)
        };
        assert_eq!(
            notification("failed", json!({})),
            [DelegationChange::Finished {
                id: "call".into(),
                outcome: DelegationOutcome::Failed,
                report: None,
                usage: DelegationUsage::default(),
            }]
        );
        assert_eq!(
            notification(
                "stopped",
                json!({"usage": {"total_tokens": 5, "tool_uses": 0, "duration_ms": 9}})
            ),
            [DelegationChange::Finished {
                id: "call".into(),
                outcome: DelegationOutcome::Stopped,
                report: None,
                usage: usage(5, 0, 9),
            }]
        );
        // Under a hand-back the report has its own field.
        assert_eq!(
            notification(
                "completed",
                json!({"handback": true, "handback_report": "Handed back"})
            ),
            [DelegationChange::Finished {
                id: "call".into(),
                outcome: DelegationOutcome::Completed,
                report: Some("Handed back".into()),
                usage: DelegationUsage::default(),
            }]
        );
        assert!(notification("unknown", json!({})).is_empty());
    }
}
