//! Settings for one process only, passed in `OPENCODE_CONFIG_CONTENT`. The user's own files
//! are never written.
use serde_json::{Value, json};
use smaller_talk_application::ExecutionError;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

pub(super) const VARIABLE: &str = "OPENCODE_CONFIG_CONTENT";
/// The agent Supervised runs in, so that its rules are known.
pub(super) const AGENT: &str = "build";
const SUPERVISED: [&str; 2] = ["shell", "edit"];

/// Only settings belonging to this invocation. OpenCode merges them with its own files.
pub(super) fn content(
    supervised: bool,
    linked: Option<(String, &str)>,
    instructions: Option<&Path>,
) -> Option<String> {
    let mut config = json!({});
    if let Some(path) = instructions {
        config["instructions"] = json!([path]);
    }
    let mut rules = Vec::new();
    if supervised {
        for action in SUPERVISED {
            rules.push(json!({"action":action, "resource":"*", "effect":"ask"}));
        }
    }
    // ACP-supplied servers wrap tools in JavaScript. Expose our server directly so
    // the approval card receives the structured chat title, brief and model.
    if let Some((name, url)) = linked {
        config["mcp"]["servers"][&name] = json!({
            "type":"remote", "url":url, "oauth":false, "codemode":false,
            "headers":{"Authorization":format!("{{env:{}}}",crate::linked_chats::TOKEN_VARIABLE)}
        });
        rules.push(json!({"action":format!("{name}_start_chat"),"resource":"*","effect":"ask"}));
    }
    if !rules.is_empty() {
        config["permissions"] = json!(rules);
        config["agents"][AGENT]["permissions"] = json!(rules);
    }
    (config != json!({})).then(|| config.to_string())
}

/// Never parse or overwrite inherited inline settings. Use the CLI's other
/// configuration source in that case, keeping the temporary file for the session.
pub(super) fn apply(
    command: &mut Command,
    check: &mut Command,
    content: Option<String>,
) -> Result<Option<tempfile::NamedTempFile>, ExecutionError> {
    let Some(content) = content else {
        return Ok(None);
    };
    if std::env::var_os(VARIABLE).is_none() {
        command.env(VARIABLE, &content);
        check.env(VARIABLE, content);
        return Ok(None);
    }
    if std::env::var_os("OPENCODE_CONFIG").is_some() {
        return Err(ExecutionError::new(
            "OpenCode already uses both configuration overrides. Move one into your OpenCode settings to leave room for chat controls.",
        ));
    }
    let failed = |e| ExecutionError::with_source("Could not prepare OpenCode settings", e);
    let file = tempfile::Builder::new()
        .suffix(".json")
        .tempfile()
        .map_err(failed)?;
    std::fs::write(file.path(), content).map_err(failed)?;
    command.env("OPENCODE_CONFIG", file.path());
    check.env("OPENCODE_CONFIG", file.path());
    Ok(Some(file))
}

/// Whether the effective rules still ask for commands and file changes.
fn asks(agents: &Value) -> bool {
    let list = agents.get("data").unwrap_or(agents);
    let Some(rules) = list
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["id"] == AGENT)
        .and_then(|a| a["permissions"].as_array())
    else {
        return false;
    };
    SUPERVISED.iter().all(|action| {
        let applies = |rule: &&Value| rule["action"] == *action || rule["action"] == "*";
        let Some(ask) = rules
            .iter()
            .rposition(|rule| applies(&rule) && rule["resource"] == "*" && rule["effect"] == "ask")
        else {
            return false;
        };
        !rules[ask + 1..]
            .iter()
            .filter(applies)
            .any(|rule| rule["effect"] == "allow")
    })
}

/// Ask the CLI for the rules it will apply, since managed settings can outrank ours.
pub(super) async fn verify_supervised(
    mut command: Command,
    directory: &Path,
) -> Result<(), ExecutionError> {
    let refused = || {
        ExecutionError::new(
            "OpenCode's effective rules do not ask before commands and file changes, so Supervised is unavailable. Check managed OpenCode settings or choose other permissions.",
        )
    };
    command
        .args(["--standalone", "debug", "agents"])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(30), command.output())
        .await
        .map_err(|_| ExecutionError::new("OpenCode's permission check timed out"))?
        .map_err(|e| ExecutionError::with_source("Could not check OpenCode permissions", e))?;
    let agents = serde_json::from_slice(&output.stdout).map_err(|_| refused())?;
    if output.status.success() && asks(&agents) {
        Ok(())
    } else {
        Err(refused())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str, resource: &str, effect: &str) -> Value {
        json!({"action": action, "resource": resource, "effect": effect})
    }

    #[test]
    fn only_the_requested_controls_are_configured() {
        assert_eq!(content(false, None, None), None);
        let text = content(
            true,
            Some(("app".into(), "http://127.0.0.1/mcp")),
            Some(Path::new("/tmp/instructions.md")),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["permissions"].as_array().unwrap().len(), 3);
        assert_eq!(
            value["agents"]["build"]["permissions"][0]["action"],
            "shell"
        );
        assert_eq!(value["instructions"][0], "/tmp/instructions.md");
    }

    #[test]
    fn a_later_allow_means_supervised_is_not_in_force() {
        let agents = |rules: Vec<Value>| json!([{"id": "build", "permissions": rules}]);
        let ask = vec![
            rule("*", "*", "allow"),
            rule("shell", "*", "ask"),
            rule("edit", "*", "ask"),
        ];
        assert!(asks(&agents(ask.clone())));
        for later in [rule("shell", "git *", "allow"), rule("*", "*", "allow")] {
            let mut rules = ask.clone();
            rules.push(later);
            assert!(!asks(&agents(rules)));
        }
        assert!(!asks(&agents(vec![rule("*", "*", "allow")])));
        assert!(!asks(&json!([])));
    }
}
