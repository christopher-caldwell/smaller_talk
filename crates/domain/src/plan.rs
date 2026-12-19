//! The step-by-step list a provider keeps while it works, shown live in the transcript.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    /// Present-tense wording for the step while it runs, such as "Running tests".
    pub active_form: Option<String>,
    pub status: StepStatus,
}

/// One change a provider made to its list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlanChange {
    /// The provider sent its whole list (a Codex plan, or Claude's `TodoWrite`).
    Replace(Vec<PlanStep>),
    /// The optional explanation Codex sends with its list; a later `Replace` clears it.
    Explain(Option<String>),
    /// Tool call `call` asked for a step; its ID arrives with the call's result.
    Create {
        call: String,
        step: PlanStep,
    },
    Created {
        call: String,
        id: String,
    },
    CreateFailed {
        call: String,
    },
    Update {
        id: String,
        status: Option<StepStatus>,
        text: Option<String>,
        active_form: Option<String>,
    },
    Delete {
        id: String,
    },
}

/// A chat's current list. Claude's tasks outlive a turn, so later updates refer to IDs
/// created earlier in the same provider session.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChatPlan {
    /// The provider session the task IDs belong to.
    pub session: Option<String>,
    /// The user message of the turn that last changed the list; the list shows after that turn.
    pub anchor: Option<Uuid>,
    /// Codex's one-line explanation of its list, shown above the steps.
    #[serde(default)]
    pub explanation: Option<String>,
    #[serde(default)]
    tasks: Vec<(String, PlanStep)>,
    #[serde(default)]
    pending: Vec<(String, PlanStep)>,
    #[serde(default)]
    list: Vec<PlanStep>,
}

impl ChatPlan {
    /// Tasks with IDs and those awaiting one, in creation order; otherwise the last whole list.
    pub fn steps(&self) -> Vec<PlanStep> {
        let tasks: Vec<_> = self
            .tasks
            .iter()
            .chain(&self.pending)
            .map(|(_, step)| step.clone())
            .collect();
        if tasks.is_empty() {
            self.list.clone()
        } else {
            tasks
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.pending.is_empty() && self.list.is_empty()
    }

    /// The step being worked on now, if any.
    pub fn active(&self) -> Option<PlanStep> {
        self.steps()
            .into_iter()
            .find(|s| s.status == StepStatus::InProgress)
    }

    /// Applies `change`, returning whether the shown steps may have changed.
    pub fn apply(&mut self, change: PlanChange) -> bool {
        match change {
            PlanChange::Replace(list) => {
                // The whole list supersedes tasks made earlier, so the newer kind shows.
                self.list = list;
                self.tasks.clear();
                self.explanation = None;
            }
            PlanChange::Explain(text) => self.explanation = text,
            PlanChange::Create { call, step } => self.pending.push((call, step)),
            PlanChange::Created { call, id } => {
                let Some(index) = self.pending.iter().position(|(c, _)| *c == call) else {
                    return false;
                };
                let (_, step) = self.pending.remove(index);
                if !self.tasks.iter().any(|(task, _)| *task == id) {
                    self.tasks.push((id, step));
                }
            }
            PlanChange::CreateFailed { call } => {
                let before = self.pending.len();
                self.pending.retain(|(c, _)| *c != call);
                return self.pending.len() != before;
            }
            PlanChange::Update {
                id,
                status,
                text,
                active_form,
            } => {
                let index = match self.tasks.iter().position(|(task, _)| *task == id) {
                    Some(index) => index,
                    // A task this app never saw created shows only if the update names it;
                    // a bare ID could also be a failed update for a task that doesn't exist.
                    None => {
                        let Some(text) = text.clone() else {
                            return false;
                        };
                        let step = PlanStep {
                            text,
                            ..Default::default()
                        };
                        self.tasks.push((id, step));
                        self.tasks.len() - 1
                    }
                };
                let step = &mut self.tasks[index].1;
                if let Some(status) = status {
                    step.status = status;
                }
                if let Some(text) = text {
                    step.text = text;
                }
                if active_form.is_some() {
                    step.active_form = active_form;
                }
            }
            PlanChange::Delete { id } => {
                let before = self.tasks.len();
                self.tasks.retain(|(task, _)| *task != id);
                return self.tasks.len() != before;
            }
        }
        true
    }

    /// Starts over for a different provider session, whose task IDs mean something else.
    pub fn reset_for(&mut self, session: Option<String>) {
        *self = Self {
            session,
            ..Default::default()
        };
    }

    /// Drops steps still waiting for an ID; a finished turn can no longer deliver it.
    pub fn forget_pending(&mut self) {
        self.pending.clear();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(text: &str, status: StepStatus) -> PlanStep {
        PlanStep {
            text: text.into(),
            active_form: None,
            status,
        }
    }
    fn texts(plan: &ChatPlan) -> Vec<(String, StepStatus)> {
        plan.steps()
            .into_iter()
            .map(|s| (s.text, s.status))
            .collect()
    }

    #[test]
    fn an_explanation_lasts_until_the_next_whole_list_and_loads_from_older_chats() {
        let mut plan = ChatPlan::default();
        plan.apply(PlanChange::Replace(vec![step("A", StepStatus::Pending)]));
        plan.apply(PlanChange::Explain(Some("Why".into())));
        let saved = serde_json::to_string(&plan).unwrap();
        let loaded: ChatPlan = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.explanation.as_deref(), Some("Why"));
        plan.apply(PlanChange::Replace(vec![step("B", StepStatus::Pending)]));
        assert_eq!(plan.explanation, None);
        let older: ChatPlan = serde_json::from_str(r#"{"session":null,"anchor":null}"#).unwrap();
        assert_eq!(older.explanation, None);
    }

    #[test]
    fn created_tasks_keep_order_and_take_updates_by_id() {
        let mut plan = ChatPlan::default();
        plan.apply(PlanChange::Create {
            call: "a".into(),
            step: step("Read code", StepStatus::Pending),
        });
        plan.apply(PlanChange::Create {
            call: "b".into(),
            step: step("Fix bug", StepStatus::Pending),
        });
        // Results can arrive out of order; display order follows creation.
        plan.apply(PlanChange::Created {
            call: "a".into(),
            id: "1".into(),
        });
        assert_eq!(
            texts(&plan),
            [
                ("Read code".into(), StepStatus::Pending),
                ("Fix bug".into(), StepStatus::Pending)
            ]
        );
        plan.apply(PlanChange::Created {
            call: "b".into(),
            id: "2".into(),
        });
        plan.apply(PlanChange::Update {
            id: "1".into(),
            status: Some(StepStatus::Completed),
            text: None,
            active_form: None,
        });
        plan.apply(PlanChange::Update {
            id: "2".into(),
            status: Some(StepStatus::InProgress),
            text: None,
            active_form: Some("Fixing the bug".into()),
        });
        assert_eq!(
            plan.active().unwrap().active_form.as_deref(),
            Some("Fixing the bug")
        );
        plan.apply(PlanChange::Delete { id: "1".into() });
        assert_eq!(texts(&plan), [("Fix bug".into(), StepStatus::InProgress)]);
    }

    #[test]
    fn failed_creates_vanish_and_unknown_ids_show_only_when_named() {
        let mut plan = ChatPlan::default();
        plan.apply(PlanChange::Create {
            call: "a".into(),
            step: step("Doomed", StepStatus::Pending),
        });
        assert!(plan.apply(PlanChange::CreateFailed { call: "a".into() }));
        assert!(plan.steps().is_empty());
        let update = |text: Option<&str>| PlanChange::Update {
            id: "7".into(),
            status: Some(StepStatus::InProgress),
            text: text.map(str::to_owned),
            active_form: None,
        };
        assert!(!plan.apply(update(None)), "a bare ID is not a step");
        assert!(plan.is_empty());
        assert!(plan.apply(update(Some("Ship it"))));
        assert_eq!(texts(&plan), [("Ship it".into(), StepStatus::InProgress)]);
    }

    #[test]
    fn a_whole_list_replaces_earlier_tasks() {
        let mut plan = ChatPlan::default();
        plan.apply(PlanChange::Update {
            id: "1".into(),
            status: None,
            text: Some("Old task".into()),
            active_form: None,
        });
        plan.apply(PlanChange::Replace(vec![step(
            "New list",
            StepStatus::Pending,
        )]));
        assert_eq!(texts(&plan), [("New list".into(), StepStatus::Pending)]);
    }

    #[test]
    fn whole_lists_show_only_without_tasks_and_a_new_session_starts_over() {
        let mut plan = ChatPlan::default();
        plan.apply(PlanChange::Replace(vec![step(
            "Plan",
            StepStatus::Completed,
        )]));
        assert_eq!(texts(&plan), [("Plan".into(), StepStatus::Completed)]);
        plan.apply(PlanChange::Create {
            call: "a".into(),
            step: step("Task", StepStatus::Pending),
        });
        assert_eq!(texts(&plan), [("Task".into(), StepStatus::Pending)]);
        plan.forget_pending();
        assert_eq!(texts(&plan), [("Plan".into(), StepStatus::Completed)]);
        plan.reset_for(Some("session-2".into()));
        assert!(plan.steps().is_empty());
        assert_eq!(plan.session.as_deref(), Some("session-2"));
    }

    #[test]
    fn saved_plans_round_trip() {
        let mut plan = ChatPlan {
            session: Some("s".into()),
            anchor: Some(Uuid::from_u128(5)),
            ..Default::default()
        };
        plan.apply(PlanChange::Update {
            id: "1".into(),
            status: Some(StepStatus::Completed),
            text: Some("Done".into()),
            active_form: None,
        });
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(serde_json::from_str::<ChatPlan>(&json).unwrap(), plan);
    }
}
