//! Exercise dispatch through the real catalog cache, ACP adapter and SQLite queue.
#![cfg(unix)]
mod sqlite;
#[allow(dead_code)]
mod support;

use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::AgentRouter;
use std::{
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

const DEEPSEEK: &str = "deepseek/deepseek-flash";
const ICEMAN: &str = "opencode/iceman-free";

const CLI: &str = r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path
home = Path(__file__).resolve().parent
models = ['opencode/iceman-free', 'deepseek/deepseek-flash']
current = models[0]
scenario = (home / 'scenario').read_text()
def log(line):
    with (home / 'calls').open('a') as f: print(line, file=f)
for line in sys.stdin:
    req = json.loads(line)
    method, params = req['method'], req['params']
    result = {}
    if method == 'initialize':
        result = {'protocolVersion': 1}
    if method in ('session/new', 'session/resume'):
        discovery = Path(params['cwd']).resolve() != home
        log('discover' if discovery else 'execute')
    if method == 'session/set_config_option':
        wanted = params['value']
        if discovery and scenario == 'missing':
            models.remove('deepseek/deepseek-flash')
        if discovery and scenario == 'rejected' and wanted == models[0]:
            print(json.dumps({'jsonrpc':'2.0', 'id':req['id'], 'error':{'code':-32602, 'message':'gone'}}), flush=True)
            continue
        if discovery and scenario == 'transient' and wanted == models[1]:
            scenario = 'healthy'
            current = models[0]
        elif (discovery and scenario == wanted) or (not discovery and scenario == 'execution'):
            current = next(m for m in models if m != wanted)
        else:
            current = wanted
    if method in ('session/new', 'session/resume', 'session/set_config_option'):
        result = {'sessionId': 'test', 'configOptions': [{'id': 'model', 'currentValue': current,
                  'options': [{'value': m} for m in models]}]}
    if method == 'session/prompt':
        log('prompt ' + current)
        print(json.dumps({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':'test',
              'update':{'sessionUpdate':'agent_message_chunk','messageId':'reply','content':{'type':'text','text':'ok'}}}}))
        result = {'stopReason': 'end_turn'}
    print(json.dumps({'jsonrpc':'2.0', 'id':req['id'], 'result':result}), flush=True)
"#;

#[derive(Default)]
struct Log(Mutex<Vec<DiagnosticEvent>>);
impl DiagnosticLog for Log {
    fn record(&self, event: &DiagnosticEvent) {
        if event.source == "opencode" && event.kind == "selection_failed" {
            self.0.lock().unwrap().push(event.clone());
        }
    }
}

#[tokio::test]
async fn linked_follow_up_checks_the_saved_model_after_catalog_expiry() {
    let log = Arc::new(Log::default());
    assert!(install_diagnostic_log(log.clone()));
    for (scenario, phase, model, reason, succeeds) in [
        (
            "transient",
            "discovery",
            DEEPSEEK,
            "selection_mismatch",
            true,
        ),
        (ICEMAN, "discovery", ICEMAN, "selection_mismatch", true),
        ("rejected", "discovery", ICEMAN, "request_rejected", true),
        (DEEPSEEK, "discovery", DEEPSEEK, "selection_mismatch", false),
        ("missing", "discovery", DEEPSEEK, "not_listed", false),
        (
            "execution",
            "execution",
            DEEPSEEK,
            "selection_mismatch",
            false,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let cli = home.join("opencode");
        std::fs::write(&cli, CLI).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let router = AgentRouter::configured(|p| (cli.clone(), p == Provider::OpenCode));
        let db = sqlite::store(&home.join("chat.sqlite3")).await;
        let chat = ChatService::new(db.clone(), db.clone())
            .create_empty_chat()
            .await
            .unwrap()
            .id;
        WorkspaceService::new(db.clone(), db.clone())
            .save_preferences(
                chat,
                ChatPreferences {
                    execution: ExecutionSettings {
                        provider: Provider::OpenCode,
                        model: Some(DEEPSEEK.into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let service = ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            router.clone(),
            home.clone(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_accepted_input_writes(db.clone());
        let (queue, mut events) = support::queue(&db, Arc::new(service));
        std::fs::write(home.join("scenario"), "healthy").unwrap();
        assert_eq!(
            router
                .capabilities(Provider::OpenCode)
                .await
                .unwrap()
                .models
                .len(),
            2
        );
        std::fs::write(home.join("scenario"), scenario).unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(301)).await;
        tokio::time::resume();

        let id = Uuid::new_v4();
        let draft = Draft {
            text: "private follow-up".into(),
            ..Default::default()
        };
        queue
            .enqueue_linked(LinkedEnqueueInput {
                chat_id: chat,
                id,
                draft: draft.clone(),
                merge_into: None,
                clear_draft: false,
            })
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let QueueEvent::Finished(_, result) = events.recv().await.unwrap() {
                    break result;
                }
            }
        })
        .await
        .unwrap();
        let calls = std::fs::read_to_string(home.join("calls")).unwrap();
        assert_eq!(calls.matches("discover").count(), 2);
        let saved = db.queue(chat).await.unwrap();
        if succeeds {
            result.unwrap();
            assert_eq!(
                calls,
                format!("discover\ndiscover\nexecute\nprompt {DEEPSEEK}\n")
            );
            assert!(saved.entries.is_empty());
        } else {
            result.unwrap_err();
            assert!(
                saved.paused.as_deref().unwrap().contains(DEEPSEEK),
                "{:?}",
                saved.paused
            );
            assert_eq!(saved.entries[0].id, id);
            assert_eq!(saved.entries[0].draft, draft);
            assert!(!calls.contains("prompt"));
        }
        let failures = std::mem::take(&mut *log.0.lock().unwrap());
        let expected_failures = if scenario == ICEMAN || scenario == DEEPSEEK {
            2
        } else {
            1
        };
        assert_eq!(
            failures
                .iter()
                .filter(|e| e.facts["phase"] == phase
                    && e.facts["requested"] == model
                    && e.facts["reason"] == reason)
                .count(),
            expected_failures,
            "{failures:?}"
        );
        assert!(!format!("{failures:?}").contains("private follow-up"));
    }
}
