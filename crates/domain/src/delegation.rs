//! Work the chat's agent handed to another agent, shown in the transcript while it runs and
//! after it reports back.
//!
//! The concept is deliberately small. A delegation is something the user can see: what was
//! handed off (its label), who did it (the model), how it went (status, report) and what it
//! cost (usage). How the delegate worked, including anything it wrote before its report, is
//! not part of it, and a delegate that delegates in turn adds a sibling run, not a child: the
//! chat shows one flat list of runs in the order they started.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationStatus {
    #[default]
    Running,
    Completed,
    Failed,
    /// Ended before it finished, by the user or by the agent that started it.
    Stopped,
}

/// How a run ended; a run cannot be reported finished while still running.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelegationOutcome {
    Completed,
    Failed,
    Stopped,
}

impl From<DelegationOutcome> for DelegationStatus {
    fn from(outcome: DelegationOutcome) -> Self {
        match outcome {
            DelegationOutcome::Completed => Self::Completed,
            DelegationOutcome::Failed => Self::Failed,
            DelegationOutcome::Stopped => Self::Stopped,
        }
    }
}

/// What a run has cost so far. Each figure is shown only when known.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DelegationUsage {
    pub tokens: Option<u64>,
    /// Actions the delegate took with its tools, such as reading a file or running a command.
    pub tool_calls: Option<u64>,
    pub duration_ms: Option<u64>,
}

impl DelegationUsage {
    /// Takes each figure `newer` knows and keeps the rest.
    fn merge(&mut self, newer: DelegationUsage) {
        self.tokens = newer.tokens.or(self.tokens);
        self.tool_calls = newer.tool_calls.or(self.tool_calls);
        self.duration_ms = newer.duration_ms.or(self.duration_ms);
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Delegation {
    /// Names the run among the chat's runs; chosen by whoever reports the changes.
    pub id: String,
    /// A short human name for the handed-off work, such as "Read the config files".
    pub label: String,
    /// The model doing the work: the one asked for until the one actually used is known.
    pub model: Option<String>,
    pub status: DelegationStatus,
    /// What the delegate handed back. Expected once the run has completed; a failed or
    /// stopped run may carry an explanation here instead.
    pub report: Option<String>,
    #[serde(default)]
    pub usage: DelegationUsage,
    /// The user message of the turn that started the run; the run shows after that turn,
    /// even when it finishes during a later one.
    pub anchor: Uuid,
}

/// One thing that happened to a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DelegationChange {
    Started {
        id: String,
        label: String,
        /// The model asked for, if the agent named one.
        model: Option<String>,
    },
    /// The model that actually does, or did, the work. May arrive after the run finished.
    ModelResolved {
        id: String,
        model: String,
    },
    Progress {
        id: String,
        usage: DelegationUsage,
    },
    /// A run can be reported finished more than once, for example first that it ended and
    /// then what it reported. A later report replaces the outcome and fills in or replaces
    /// the report and usage figures it carries.
    Finished {
        id: String,
        outcome: DelegationOutcome,
        report: Option<String>,
        usage: DelegationUsage,
    },
}

impl DelegationChange {
    pub fn id(&self) -> &str {
        match self {
            Self::Started { id, .. }
            | Self::ModelResolved { id, .. }
            | Self::Progress { id, .. }
            | Self::Finished { id, .. } => id,
        }
    }
}

/// A chat's runs, in the order they started.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatDelegations {
    #[serde(default)]
    runs: Vec<Delegation>,
    /// Changes for runs not yet started, kept until their start arrives. Not saved: they
    /// belong to a stream that is still being read.
    #[serde(skip)]
    early: Vec<Delegation>,
}

impl ChatDelegations {
    pub fn runs(&self) -> &[Delegation] {
        &self.runs
    }

    pub fn get(&self, id: &str) -> Option<&Delegation> {
        self.runs.iter().find(|run| run.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Runs started during the turn of user message `anchor`.
    pub fn anchored_to(&self, anchor: Uuid) -> impl Iterator<Item = &Delegation> {
        self.runs.iter().filter(move |run| run.anchor == anchor)
    }

    pub fn has_running(&self) -> bool {
        self.runs
            .iter()
            .any(|run| run.status == DelegationStatus::Running)
    }

    /// Applies `change`, which arrived during the turn of user message `turn`, returning
    /// whether the shown runs may have changed.
    ///
    /// Changes may arrive out of order or more than once: a start never reopens a finished
    /// run, progress after the end is ignored, and changes for a run not yet started are
    /// held until it starts.
    pub fn apply(&mut self, turn: Uuid, change: DelegationChange) -> bool {
        if let Some(index) = self.runs.iter().position(|run| run.id == change.id()) {
            return update(&mut self.runs[index], change);
        }
        match change {
            DelegationChange::Started { id, label, model } => {
                let mut run = match self.early.iter().position(|run| run.id == id) {
                    Some(index) => self.early.remove(index),
                    None => Delegation {
                        id,
                        ..Default::default()
                    },
                };
                run.label = label;
                // The model already resolved for this run is more exact than the one asked for.
                run.model = run.model.or(model);
                run.anchor = turn;
                self.runs.push(run);
                true
            }
            change => {
                let index = match self.early.iter().position(|run| run.id == change.id()) {
                    Some(index) => index,
                    None => {
                        self.early.push(Delegation {
                            id: change.id().to_owned(),
                            ..Default::default()
                        });
                        self.early.len() - 1
                    }
                };
                update(&mut self.early[index], change);
                false
            }
        }
    }

    /// Drops changes still waiting for their run to start; a finished turn can no longer
    /// deliver the start.
    pub fn forget_unstarted(&mut self) {
        self.early.clear();
    }

    pub fn has_unstarted(&self) -> bool {
        !self.early.is_empty()
    }

    /// Marks every run still running as stopped, returning whether any was. No run outlives
    /// the turn that is reading it: when that turn ends, for whatever reason, nothing more
    /// will be heard about its runs.
    pub fn stop_running(&mut self) -> bool {
        let mut stopped = false;
        for run in &mut self.runs {
            if run.status == DelegationStatus::Running {
                run.status = DelegationStatus::Stopped;
                stopped = true;
            }
        }
        stopped
    }
}

/// Applies `change` to a run it names, returning whether anything shown changed.
fn update(run: &mut Delegation, change: DelegationChange) -> bool {
    let before = run.clone();
    match change {
        DelegationChange::Started { label, model, .. } => {
            // A repeated start may rename the work but never reopens or resets the run.
            if !label.is_empty() {
                run.label = label;
            }
            run.model = run.model.take().or(model);
        }
        DelegationChange::ModelResolved { model, .. } => run.model = Some(model),
        DelegationChange::Progress { usage, .. } => {
            // The figures given at the end are final; late progress must not replace them.
            if run.status == DelegationStatus::Running {
                run.usage.merge(usage);
            }
        }
        DelegationChange::Finished {
            outcome,
            report,
            usage,
            ..
        } => {
            run.status = outcome.into();
            if report.is_some() {
                run.report = report;
            }
            run.usage.merge(usage);
        }
    }
    *run != before
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURN: Uuid = Uuid::from_u128(1);
    const LATER: Uuid = Uuid::from_u128(2);

    fn started(id: &str, label: &str, model: Option<&str>) -> DelegationChange {
        DelegationChange::Started {
            id: id.into(),
            label: label.into(),
            model: model.map(str::to_owned),
        }
    }
    fn usage(tokens: u64, tool_calls: Option<u64>, duration_ms: Option<u64>) -> DelegationUsage {
        DelegationUsage {
            tokens: Some(tokens),
            tool_calls,
            duration_ms,
        }
    }
    fn progress(id: &str, usage: DelegationUsage) -> DelegationChange {
        DelegationChange::Progress {
            id: id.into(),
            usage,
        }
    }
    fn finished(
        id: &str,
        outcome: DelegationOutcome,
        report: Option<&str>,
        usage: DelegationUsage,
    ) -> DelegationChange {
        DelegationChange::Finished {
            id: id.into(),
            outcome,
            report: report.map(str::to_owned),
            usage,
        }
    }

    #[test]
    fn a_run_goes_from_start_through_progress_to_its_report() {
        let mut runs = ChatDelegations::default();
        assert!(runs.apply(TURN, started("a", "Read the config", Some("small"))));
        assert!(runs.has_running());
        assert!(runs.apply(
            TURN,
            DelegationChange::ModelResolved {
                id: "a".into(),
                model: "small-2".into()
            }
        ));
        assert!(runs.apply(TURN, progress("a", usage(100, Some(1), None))));
        // A figure the newer progress lacks is kept.
        assert!(runs.apply(TURN, progress("a", usage(250, None, Some(900)))));
        assert!(runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Completed,
                Some("line one"),
                usage(300, Some(2), Some(1500)),
            )
        ));
        let run = runs.get("a").unwrap();
        assert_eq!(run.label, "Read the config");
        assert_eq!(run.model.as_deref(), Some("small-2"));
        assert_eq!(run.status, DelegationStatus::Completed);
        assert_eq!(run.report.as_deref(), Some("line one"));
        assert_eq!(run.usage, usage(300, Some(2), Some(1500)));
        assert_eq!(run.anchor, TURN);
        assert!(!runs.has_running());
    }

    #[test]
    fn runs_keep_start_order_and_the_turn_that_started_them() {
        let mut runs = ChatDelegations::default();
        runs.apply(TURN, started("a", "First", None));
        runs.apply(TURN, started("b", "Second", None));
        // A run started earlier can finish during a later turn; it stays with its own turn.
        runs.apply(
            LATER,
            finished(
                "a",
                DelegationOutcome::Completed,
                Some("done"),
                Default::default(),
            ),
        );
        runs.apply(LATER, started("c", "Third", None));
        let labels: Vec<_> = runs.runs().iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["First", "Second", "Third"]);
        let first_turn: Vec<_> = runs.anchored_to(TURN).map(|r| r.id.as_str()).collect();
        assert_eq!(first_turn, ["a", "b"]);
    }

    #[test]
    fn repeated_starts_neither_duplicate_nor_reopen_a_run() {
        let mut runs = ChatDelegations::default();
        runs.apply(TURN, started("a", "Read", Some("small")));
        assert!(!runs.apply(TURN, started("a", "Read", Some("other"))));
        assert_eq!(runs.runs().len(), 1);
        assert_eq!(runs.get("a").unwrap().model.as_deref(), Some("small"));
        runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Failed,
                Some("no such file"),
                Default::default(),
            ),
        );
        assert!(!runs.apply(LATER, started("a", "Read", None)));
        let run = runs.get("a").unwrap();
        assert_eq!(run.status, DelegationStatus::Failed);
        assert_eq!(run.anchor, TURN);
    }

    #[test]
    fn progress_after_the_end_does_not_replace_final_figures() {
        let mut runs = ChatDelegations::default();
        runs.apply(TURN, started("a", "Read", None));
        runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Completed,
                Some("r"),
                usage(300, Some(2), Some(10)),
            ),
        );
        assert!(!runs.apply(TURN, progress("a", usage(120, Some(1), Some(5)))));
        assert_eq!(runs.get("a").unwrap().usage, usage(300, Some(2), Some(10)));
    }

    #[test]
    fn a_later_finish_fills_in_the_report_without_erasing_it() {
        let mut runs = ChatDelegations::default();
        runs.apply(TURN, started("a", "Read", None));
        // First only that it ended, then what it reported.
        runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Completed,
                None,
                usage(300, None, None),
            ),
        );
        assert_eq!(runs.get("a").unwrap().report, None);
        assert!(runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Completed,
                Some("line one"),
                Default::default()
            ),
        ));
        // An identical repeat changes nothing, and a bare repeat keeps the report.
        assert!(!runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Completed,
                Some("line one"),
                Default::default()
            ),
        ));
        assert!(!runs.apply(
            TURN,
            finished("a", DelegationOutcome::Completed, None, Default::default()),
        ));
        let run = runs.get("a").unwrap();
        assert_eq!(run.report.as_deref(), Some("line one"));
        assert_eq!(run.usage.tokens, Some(300));
        // The model used can be learned only after the end.
        assert!(runs.apply(
            TURN,
            DelegationChange::ModelResolved {
                id: "a".into(),
                model: "small-2".into()
            }
        ));
        assert_eq!(runs.get("a").unwrap().model.as_deref(), Some("small-2"));
    }

    #[test]
    fn changes_before_the_start_wait_for_it_and_unstarted_runs_never_show() {
        let mut runs = ChatDelegations::default();
        assert!(!runs.apply(TURN, progress("a", usage(50, Some(1), None))));
        assert!(!runs.apply(
            TURN,
            DelegationChange::ModelResolved {
                id: "a".into(),
                model: "small-2".into()
            }
        ));
        assert!(!runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Completed,
                Some("early"),
                Default::default()
            ),
        ));
        assert!(
            runs.is_empty(),
            "a run without a start has no label to show"
        );
        assert!(runs.has_unstarted());
        assert!(runs.apply(TURN, started("a", "Read", Some("small"))));
        let run = runs.get("a").unwrap();
        assert_eq!(run.status, DelegationStatus::Completed);
        assert_eq!(run.report.as_deref(), Some("early"));
        assert_eq!(run.model.as_deref(), Some("small-2"));
        assert_eq!(run.usage.tokens, Some(50));
        assert!(!runs.has_unstarted());

        // A finish for a run that never starts is dropped with the turn.
        runs.apply(
            TURN,
            finished(
                "ghost",
                DelegationOutcome::Stopped,
                None,
                Default::default(),
            ),
        );
        runs.forget_unstarted();
        assert!(runs.get("ghost").is_none());
        assert!(runs.apply(LATER, started("ghost", "Late", None)));
        assert_eq!(runs.get("ghost").unwrap().status, DelegationStatus::Running);
    }

    #[test]
    fn stopping_the_turn_stops_only_the_runs_still_going() {
        let mut runs = ChatDelegations::default();
        runs.apply(TURN, started("done", "Read", None));
        runs.apply(
            TURN,
            finished(
                "done",
                DelegationOutcome::Completed,
                Some("r"),
                Default::default(),
            ),
        );
        runs.apply(TURN, started("going", "Search", None));
        runs.apply(TURN, progress("going", usage(40, Some(1), None)));
        assert!(runs.stop_running());
        assert_eq!(
            runs.get("done").unwrap().status,
            DelegationStatus::Completed
        );
        let stopped = runs.get("going").unwrap();
        assert_eq!(stopped.status, DelegationStatus::Stopped);
        assert_eq!(
            stopped.usage.tokens,
            Some(40),
            "its figures so far are kept"
        );
        assert!(!runs.has_running());
        assert!(!runs.stop_running(), "nothing left to stop");
    }

    #[test]
    fn saved_runs_round_trip_without_unstarted_changes() {
        let mut runs = ChatDelegations::default();
        runs.apply(TURN, started("a", "Read", Some("small")));
        runs.apply(
            TURN,
            finished(
                "a",
                DelegationOutcome::Stopped,
                None,
                usage(10, Some(0), Some(5)),
            ),
        );
        runs.apply(TURN, progress("pending", usage(1, None, None)));
        let json = serde_json::to_string(&runs).unwrap();
        let restored: ChatDelegations = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.runs(), runs.runs());
        assert!(!restored.has_unstarted());
    }
}
