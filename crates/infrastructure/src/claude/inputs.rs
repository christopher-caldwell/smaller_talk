//! Which of the messages a turn wrote to Claude it has finished answering.
//!
//! Claude reports each message written with a `uuid` through `command_lifecycle` frames
//! (`queued`, `started`, `completed`, keyed by `command_uuid`). A message written while a turn
//! is running joins that turn (`started` arrives mid-turn and one `result` answers both); one
//! written after a `result` gets a turn of its own. A turn Claude starts by itself, such as the
//! follow-up to a background run, has no command at all. So a `result` answers exactly the
//! messages that have started and not yet completed.
//!
//! A `result` may also say outright which messages it answered (`user_message_uuids`), or
//! that it closed a turn Claude started to deliver a background task's end (`origin`); both
//! are taken as given.
//!
//! Without any of these (older CLIs and the protocol fakes), each message written is assumed
//! to be answered by one `result` of its own.

use serde_json::Value;

use super::delegation::closes_follow_up;

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Written,
    Started,
    Answered,
}

#[derive(Default)]
pub(super) struct Inputs {
    written: Vec<(String, Stage)>,
    /// Claude reports lifecycles for the messages written.
    lifecycle: bool,
    /// Results still expected when there are no lifecycles to go by.
    unanswered: usize,
}

impl Inputs {
    pub(super) fn wrote(&mut self, uuid: impl Into<String>) {
        self.written.push((uuid.into(), Stage::Written));
        self.unanswered += 1;
    }

    /// Takes in one frame.
    pub(super) fn observe(&mut self, frame: &Value) {
        if frame["type"] == "command_lifecycle"
            && let Some(uuid) = frame["command_uuid"].as_str()
            && let Some((_, stage)) = self.written.iter_mut().find(|(id, _)| id == uuid)
        {
            self.lifecycle = true;
            match frame["state"].as_str() {
                Some("started") if *stage == Stage::Written => *stage = Stage::Started,
                Some("completed") => *stage = Stage::Answered,
                _ => {}
            }
        }
    }

    /// A `result` arrived. Returns whether it answered any of the messages written; if not,
    /// it closed a turn Claude started by itself.
    pub(super) fn result(&mut self, frame: &Value) -> bool {
        if closes_follow_up(frame) {
            return false;
        }
        if let Some(ids) = frame["user_message_uuids"].as_array() {
            let mut answered = false;
            for (id, stage) in &mut self.written {
                if *stage != Stage::Answered && ids.iter().any(|answered| answered == id.as_str()) {
                    *stage = Stage::Answered;
                    self.unanswered = self.unanswered.saturating_sub(1);
                    answered = true;
                }
            }
            return answered;
        }
        if !self.lifecycle {
            let answered = self.unanswered > 0;
            self.unanswered = self.unanswered.saturating_sub(1);
            return answered;
        }
        let mut answered = false;
        for (_, stage) in &mut self.written {
            if *stage == Stage::Started {
                *stage = Stage::Answered;
                answered = true;
            }
        }
        answered
    }

    /// Every message written has been answered.
    pub(super) fn done(&self) -> bool {
        self.outstanding() == 0
    }

    /// Claude is working on a message written; a turn starting now is that message's.
    pub(super) fn in_progress(&self) -> bool {
        match self.lifecycle {
            true => self
                .written
                .iter()
                .any(|(_, stage)| *stage == Stage::Started),
            false => self.unanswered > 0,
        }
    }

    pub(super) fn outstanding(&self) -> usize {
        match self.lifecycle {
            true => self
                .written
                .iter()
                .filter(|(_, stage)| *stage != Stage::Answered)
                .count(),
            false => self.unanswered,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn result() -> Value {
        json!({"type": "result"})
    }

    fn lifecycle(uuid: &str, state: &str) -> Value {
        json!({"type": "command_lifecycle", "command_uuid": uuid, "state": state})
    }

    /// As captured: a message written mid-turn joins it, and one `result` answers both.
    #[test]
    fn a_message_written_mid_turn_is_answered_by_the_same_result() {
        let mut inputs = Inputs::default();
        inputs.wrote("first");
        inputs.observe(&lifecycle("first", "queued"));
        inputs.observe(&lifecycle("first", "started"));
        inputs.wrote("steer");
        inputs.observe(&lifecycle("steer", "queued"));
        assert!(!inputs.done());
        inputs.observe(&lifecycle("steer", "started"));
        inputs.observe(&lifecycle("steer", "completed"));
        assert!(inputs.result(&result()));
        assert!(inputs.done());
    }

    /// As captured: a message written after the `result`, while a background run goes, gets
    /// its own turn; the run's follow-up turn has no command.
    #[test]
    fn a_follow_up_result_answers_no_message() {
        let mut inputs = Inputs::default();
        inputs.wrote("first");
        inputs.observe(&lifecycle("first", "started"));
        assert!(inputs.result(&result()));
        assert!(inputs.done());
        inputs.wrote("steer");
        assert!(!inputs.in_progress(), "written, not yet picked up");
        // A follow-up turn ends before the message is picked up.
        assert!(!inputs.result(&result()));
        assert!(!inputs.done());
        inputs.observe(&lifecycle("first", "completed"));
        inputs.observe(&lifecycle("steer", "queued"));
        inputs.observe(&lifecycle("steer", "started"));
        assert!(inputs.in_progress());
        assert!(inputs.result(&result()));
        assert!(inputs.done());
    }

    /// As captured: the `result` names the messages it answered, or the task end it delivered.
    #[test]
    fn a_result_that_says_what_it_answered_is_taken_at_its_word() {
        let mut inputs = Inputs::default();
        inputs.wrote("first");
        let follow_up = json!({"type": "result", "num_turns": 0,
            "origin": {"kind": "task-notification", "producer": "session-task"}});
        assert!(!inputs.result(&follow_up));
        assert!(!inputs.done());
        let other = json!({"type": "result", "user_message_uuids": ["someone-else"]});
        assert!(!inputs.result(&other));
        let own = json!({"type": "result", "user_message_uuids": ["first"]});
        assert!(inputs.result(&own));
        assert!(inputs.done());
    }

    #[test]
    fn without_lifecycles_each_message_has_a_result() {
        let mut inputs = Inputs::default();
        inputs.wrote("first");
        inputs.wrote("steer");
        assert!(inputs.result(&result()));
        assert!(!inputs.done());
        assert!(inputs.result(&result()));
        assert!(inputs.done());
        assert!(!inputs.result(&result()));
    }
}
