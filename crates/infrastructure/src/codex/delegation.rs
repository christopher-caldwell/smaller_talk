//! Reads Codex sub-agents as delegated runs.
//!
//! The chat's thread announces a sub-agent with a `subAgentActivity` item naming the
//! sub-agent's own thread, which also names the run. That thread's frames arrive on the same
//! connection: its token usage, its final message (the report) and its `turn/completed`. They
//! are read here and kept out of the reply. The mapping follows
//! `docs/delegation-provider-signals.md` (stage 3).

use std::collections::HashMap;

use serde_json::Value;
use smaller_talk_domain::{DelegationChange, DelegationOutcome, DelegationUsage};

/// The sub-agents started while reading one turn, by thread.
#[derive(Default)]
pub(super) struct Delegates {
    /// The last final message each sub-agent wrote, its report so far.
    reports: HashMap<String, Option<String>>,
}

/// What one frame meant for the turn's runs.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Routed {
    pub changes: Vec<DelegationChange>,
    /// The frame came from a sub-agent's thread and is not part of the chat's turn.
    pub delegate_frame: bool,
}

impl Delegates {
    /// Reads `frame`, which arrived while the chat's thread `main` is running a turn.
    pub(super) fn route(&mut self, frame: &Value, main: &str) -> Routed {
        let params = &frame["params"];
        let thread = params["threadId"].as_str();
        let delegate = thread.filter(|id| self.reports.contains_key(*id));
        let mut changes = Vec::new();
        // A sub-agent that starts another adds a run beside the others.
        if thread.is_some_and(|id| id == main) || delegate.is_some() {
            changes.extend(self.activity(frame));
        }
        let Some(delegate) = delegate else {
            return Routed {
                changes,
                delegate_frame: false,
            };
        };
        match frame["method"].as_str() {
            Some("thread/tokenUsage/updated") => {
                if let Some(tokens) = params["tokenUsage"]["total"]["totalTokens"].as_u64() {
                    changes.push(DelegationChange::Progress {
                        id: delegate.to_owned(),
                        usage: DelegationUsage {
                            tokens: Some(tokens),
                            ..Default::default()
                        },
                    });
                }
            }
            Some("item/completed") => {
                if let Some(text) = final_message(&params["item"]) {
                    self.reports
                        .insert(delegate.to_owned(), Some(text.to_owned()));
                }
            }
            Some("turn/completed") => {
                let turn = &params["turn"];
                let outcome = match turn["status"].as_str() {
                    Some("completed") => Some(DelegationOutcome::Completed),
                    Some("failed") => Some(DelegationOutcome::Failed),
                    Some("interrupted") => Some(DelegationOutcome::Stopped),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    let report = self
                        .reports
                        .get(delegate)
                        .cloned()
                        .flatten()
                        .or_else(|| {
                            turn["items"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .rev()
                                .find_map(final_message)
                                .map(str::to_owned)
                        })
                        .or_else(|| {
                            text(&turn["error"]["message"])
                                .filter(|_| outcome == DelegationOutcome::Failed)
                                .map(str::to_owned)
                        });
                    changes.push(DelegationChange::Finished {
                        id: delegate.to_owned(),
                        outcome,
                        report,
                        usage: DelegationUsage {
                            duration_ms: turn["durationMs"].as_u64(),
                            ..Default::default()
                        },
                    });
                }
            }
            _ => {}
        }
        Routed {
            changes,
            delegate_frame: true,
        }
    }

    fn activity(&mut self, frame: &Value) -> Option<DelegationChange> {
        if !matches!(
            frame["method"].as_str(),
            Some("item/started" | "item/completed")
        ) {
            return None;
        }
        let item = &frame["params"]["item"];
        if item["type"] != "subAgentActivity" {
            return None;
        }
        let id = text(&item["agentThreadId"])?.to_owned();
        let outcome = match item["kind"].as_str()? {
            "started" => {
                self.reports.entry(id.clone()).or_default();
                return Some(DelegationChange::Started {
                    label: label(item["agentPath"].as_str().unwrap_or_default()),
                    model: text(&item["model"]).map(str::to_owned),
                    id,
                });
            }
            "completed" => DelegationOutcome::Completed,
            "interrupted" => DelegationOutcome::Stopped,
            _ => return None,
        };
        Some(DelegationChange::Finished {
            report: self.reports.get(&id).cloned().flatten(),
            id,
            outcome,
            usage: DelegationUsage::default(),
        })
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

/// The text of a sub-agent's final message, its report.
fn final_message(item: &Value) -> Option<&str> {
    (item["type"] == "agentMessage" && item["phase"].as_str().is_none_or(|p| p == "final_answer"))
        .then(|| text(&item["text"]))
        .flatten()
}

/// A readable name from the sub-agent's path, such as "Read first line" for
/// `/root/read_first_line`.
fn label(path: &str) -> String {
    let name = path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .replace(['_', '-'], " ");
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Delegated task".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SUBAGENT: &str = include_str!("../../tests/fixtures/delegation/codex-subagent.jsonl");
    const MAIN: &str = "01a24752-6309-7ce0-b076-27e9ea7b33ce";
    const CHILD: &str = "01a24752-758a-7e60-8ed6-76c1cda45509";

    fn frames() -> Vec<Value> {
        SUBAGENT
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn labels_read_like_names() {
        assert_eq!(label("/root/read_first_line"), "Read first line");
        assert_eq!(label("/root/a/check-the--docs"), "Check the docs");
        assert_eq!(label(""), "Delegated task");
    }

    #[test]
    fn a_sub_agent_starts_reports_and_its_frames_stay_out_of_the_turn() {
        let mut delegates = Delegates::default();
        let mut changes = Vec::new();
        let mut kept_out = Vec::new();
        for (index, frame) in frames().iter().enumerate() {
            let routed = delegates.route(frame, MAIN);
            if routed.delegate_frame {
                kept_out.push(index + 1);
            }
            changes.extend(routed.changes.into_iter().map(|c| (index + 1, c)));
        }
        // Every frame of the sub-agent's thread (lines 28-43) and none of the chat's.
        let child_lines: Vec<_> = frames()
            .iter()
            .enumerate()
            .filter(|(_, f)| f["params"]["threadId"] == CHILD)
            .map(|(i, _)| i + 1)
            .collect();
        assert_eq!(kept_out, child_lines);
        assert!(kept_out.contains(&36), "the sub-agent's text deltas");

        let started = || DelegationChange::Started {
            id: CHILD.into(),
            label: "Read first line".into(),
            model: Some("gpt-6.2-sol".into()),
        };
        let tokens = |tokens| DelegationChange::Progress {
            id: CHILD.into(),
            usage: DelegationUsage {
                tokens: Some(tokens),
                ..Default::default()
            },
        };
        let finished = |report: Option<&str>, duration_ms| DelegationChange::Finished {
            id: CHILD.into(),
            outcome: DelegationOutcome::Completed,
            report: report.map(str::to_owned),
            usage: DelegationUsage {
                duration_ms,
                ..Default::default()
            },
        };
        assert_eq!(
            changes,
            [
                (25, started()),
                (26, started()),
                (34, tokens(23546)),
                (40, tokens(47158)),
                // The chat's thread says it completed before the sub-agent's turn does.
                (41, finished(Some("alpha line one"), None)),
                (43, finished(Some("alpha line one"), Some(7127))),
                (44, finished(Some("alpha line one"), None)),
            ]
        );
    }

    /// Built from the app-server schema (`SubAgentActivityKind`, `Turn.status`,
    /// `Turn.error`); no failed or interrupted sub-agent has been captured live.
    #[test]
    fn failed_and_interrupted_sub_agents_follow_the_schema() {
        let mut delegates = Delegates::default();
        let item = |kind: &str| {
            json!({"method": "item/completed", "params": {"threadId": "main", "item": {
                "type": "subAgentActivity", "id": "i", "kind": kind,
                "agentThreadId": "child", "agentPath": "/root/fix_tests"}}})
        };
        let started = delegates.route(&item("started"), "main");
        assert_eq!(
            started.changes,
            [DelegationChange::Started {
                id: "child".into(),
                label: "Fix tests".into(),
                model: None,
            }]
        );
        let failed = delegates.route(
            &json!({"method": "turn/completed", "params": {"threadId": "child", "turn": {
                "id": "t", "items": [], "status": "failed",
                "error": {"message": "Usage limit reached"}, "durationMs": 42}}}),
            "main",
        );
        assert!(failed.delegate_frame);
        assert_eq!(
            failed.changes,
            [DelegationChange::Finished {
                id: "child".into(),
                outcome: DelegationOutcome::Failed,
                report: Some("Usage limit reached".into()),
                usage: DelegationUsage {
                    duration_ms: Some(42),
                    ..Default::default()
                },
            }]
        );
        assert_eq!(
            delegates.route(&item("interrupted"), "main").changes,
            [DelegationChange::Finished {
                id: "child".into(),
                outcome: DelegationOutcome::Stopped,
                report: None,
                usage: DelegationUsage::default(),
            }]
        );
        // Another thread's frames are neither runs nor kept out.
        let stranger = json!({"method": "item/agentMessage/delta",
            "params": {"threadId": "other", "delta": "x"}});
        assert_eq!(delegates.route(&stranger, "main"), Routed::default());
    }
}
