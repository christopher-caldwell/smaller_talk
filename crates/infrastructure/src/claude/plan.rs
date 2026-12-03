//! Reads Claude Code's task tools as plan changes, following the CLI's own reducer:
//! `TaskCreate` adds a step whose ID arrives in its result ("Task #3 created successfully"),
//! `TaskUpdate` changes or deletes a step by ID, and `TodoWrite` replaces the whole list.

use serde_json::Value;
use smaller_talk_domain::{PlanChange, PlanStep, StepStatus};

/// Changes carried by one frame. Subagents keep their own lists, so only the main
/// conversation's frames count.
pub(super) fn plan_changes(frame: &Value) -> Vec<PlanChange> {
    if !frame["parent_tool_use_id"].is_null() {
        return Vec::new();
    }
    let blocks = frame["message"]["content"].as_array().into_iter().flatten();
    match frame["type"].as_str() {
        Some("assistant") => blocks
            .filter(|b| b["type"] == "tool_use")
            .filter_map(tool_call)
            .collect(),
        Some("user") => blocks
            .filter(|b| b["type"] == "tool_result")
            .filter_map(tool_result)
            .collect(),
        _ => Vec::new(),
    }
}

fn text<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| input[*key].as_str())
        .filter(|s| !s.trim().is_empty())
}

fn status(value: &Value) -> Option<StepStatus> {
    match value.as_str()? {
        "pending" => Some(StepStatus::Pending),
        "in_progress" => Some(StepStatus::InProgress),
        "completed" => Some(StepStatus::Completed),
        _ => None,
    }
}

fn tool_call(block: &Value) -> Option<PlanChange> {
    let input = &block["input"];
    match block["name"].as_str()? {
        "TaskCreate" => Some(PlanChange::Create {
            call: block["id"].as_str()?.to_owned(),
            step: PlanStep {
                text: text(input, &["subject"])?.to_owned(),
                active_form: text(input, &["activeForm", "active_form"]).map(str::to_owned),
                status: StepStatus::Pending,
            },
        }),
        "TaskUpdate" => {
            let id = text(input, &["taskId", "id", "task_id"])?.to_owned();
            if input["status"] == "deleted" {
                return Some(PlanChange::Delete { id });
            }
            Some(PlanChange::Update {
                id,
                status: status(&input["status"]),
                text: text(input, &["subject"]).map(str::to_owned),
                active_form: text(input, &["activeForm", "active_form"]).map(str::to_owned),
            })
        }
        "TodoWrite" => {
            let todos = input["todos"].as_array()?;
            let steps = todos
                .iter()
                .map(|todo| {
                    Some(PlanStep {
                        text: text(todo, &["content"])?.to_owned(),
                        active_form: text(todo, &["activeForm"]).map(str::to_owned),
                        status: status(&todo["status"])?,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(PlanChange::Replace(steps))
        }
        _ => None,
    }
}

/// Any result can be passed: the plan ignores calls that were not `TaskCreate`.
fn tool_result(block: &Value) -> Option<PlanChange> {
    let call = block["tool_use_id"].as_str()?.to_owned();
    if block["is_error"] == true {
        return Some(PlanChange::CreateFailed { call });
    }
    let content = &block["content"];
    let text = content.as_str().map(str::to_owned).unwrap_or_else(|| {
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["text"].as_str())
            .collect()
    });
    let rest = text.strip_prefix("Task #")?;
    let end = rest.find(char::is_whitespace)?;
    let (id, rest) = rest.split_at(end);
    rest.starts_with(" created successfully")
        .then(|| PlanChange::Created {
            call,
            id: id.to_owned(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assistant(blocks: Value) -> Value {
        json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": blocks}})
    }

    #[test]
    fn task_tools_become_plan_changes() {
        let frame = assistant(json!([
            {"type": "text", "text": "Planning."},
            {"type": "tool_use", "id": "call-1", "name": "TaskCreate",
             "input": {"subject": "Read code", "description": "d", "activeForm": "Reading code"}},
            {"type": "tool_use", "id": "call-2", "name": "TaskUpdate",
             "input": {"taskId": "1", "status": "in_progress"}},
            {"type": "tool_use", "id": "call-3", "name": "TaskUpdate",
             "input": {"task_id": "2", "status": "deleted"}},
            {"type": "tool_use", "id": "call-4", "name": "Bash", "input": {"command": "ls"}},
        ]));
        assert_eq!(
            plan_changes(&frame),
            [
                PlanChange::Create {
                    call: "call-1".into(),
                    step: PlanStep {
                        text: "Read code".into(),
                        active_form: Some("Reading code".into()),
                        status: StepStatus::Pending,
                    },
                },
                PlanChange::Update {
                    id: "1".into(),
                    status: Some(StepStatus::InProgress),
                    text: None,
                    active_form: None,
                },
                PlanChange::Delete { id: "2".into() },
            ]
        );
    }

    #[test]
    fn todo_write_replaces_the_list_and_invalid_lists_are_ignored() {
        let frame = assistant(json!([{"type": "tool_use", "id": "c", "name": "TodoWrite",
        "input": {"todos": [
            {"content": "A", "status": "completed", "activeForm": "Doing A"},
            {"content": "B", "status": "in_progress", "activeForm": "Doing B"},
        ]}}]));
        let [PlanChange::Replace(steps)] = &plan_changes(&frame)[..] else {
            panic!("expected one replacement");
        };
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[1].status, StepStatus::InProgress);
        let invalid = assistant(json!([{"type": "tool_use", "id": "c", "name": "TodoWrite",
            "input": {"todos": [{"content": "A", "status": "unknown"}]}}]));
        assert!(plan_changes(&invalid).is_empty());
    }

    #[test]
    fn results_assign_ids_and_subagent_frames_are_ignored() {
        let user = |content: Value, error: bool| {
            json!({"type": "user", "parent_tool_use_id": null, "message": {"content": [
                {"type": "tool_result", "tool_use_id": "call-1", "is_error": error, "content": content}
            ]}})
        };
        assert_eq!(
            plan_changes(&user(
                json!("Task #12 created successfully: Read code"),
                false
            )),
            [PlanChange::Created {
                call: "call-1".into(),
                id: "12".into()
            }]
        );
        assert_eq!(
            plan_changes(&user(
                json!([{"type": "text", "text": "Task #a1 created successfully"}]),
                false
            )),
            [PlanChange::Created {
                call: "call-1".into(),
                id: "a1".into()
            }]
        );
        assert_eq!(
            plan_changes(&user(json!("boom"), true)),
            [PlanChange::CreateFailed {
                call: "call-1".into()
            }]
        );
        assert!(plan_changes(&user(json!("file contents"), false)).is_empty());
        let mut nested = assistant(json!([{"type": "tool_use", "id": "c", "name": "TaskCreate",
            "input": {"subject": "Sub"}}]));
        nested["parent_tool_use_id"] = json!("agent-call");
        assert!(plan_changes(&nested).is_empty());
    }
}
