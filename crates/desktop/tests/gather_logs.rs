use async_trait::async_trait;
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[derive(Default)]
struct Sources {
    events: Vec<Value>,
    saved: Mutex<Vec<(String, Vec<u8>)>>,
}
#[async_trait]
impl DiagnosticSources for Sources {
    async fn recorded_events(&self) -> Result<Vec<Value>, ExecutionError> {
        Ok(self.events.clone())
    }
    async fn provider_session(
        &self,
        binding: &ExecutionBinding,
    ) -> Result<Option<Vec<Value>>, ExecutionError> {
        Ok(Some(vec![
            json!({"type": "result", "session": binding.native_session_id}),
        ]))
    }
    async fn environment(&self) -> Value {
        json!({"app_version": "test"})
    }
    async fn save_bundle(
        &self,
        name: &str,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<PathBuf, ExecutionError> {
        *self.saved.lock().unwrap() = files;
        Ok(PathBuf::from(format!("/tmp/{name}.zip")))
    }
}

/// Stands in for the chat's model: records what it was sent and returns a fixed report.
struct Model {
    report: String,
    sent: Mutex<Option<TextGenerationInput>>,
}
#[async_trait]
impl TextGenerator for Model {
    async fn support(&self, _: Provider) -> Result<(), ExecutionError> {
        Ok(())
    }
    async fn generate(&self, input: TextGenerationInput) -> Result<String, ExecutionError> {
        *self.sent.lock().unwrap() = Some(input);
        Ok(self.report.clone())
    }
}

fn settings(model: Option<&str>) -> ExecutionSettings {
    ExecutionSettings {
        provider: Provider::Claude,
        model: model.map(str::to_owned),
        ..Default::default()
    }
}

#[tokio::test]
async fn gathered_logs_export_only_facts_and_a_redacted_model_report() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap();
    db.rename_chat(chat.id, "Acme billing outage".into())
        .await
        .unwrap();
    db.save_execution_binding(
        chat.id,
        ExecutionBinding {
            adapter_key: "claude".into(),
            native_session_id: "native-1".into(),
            instructions_fingerprint: None,
        },
    )
    .await
    .unwrap();
    db.append_message(NewMessage {
        id: Uuid::new_v4(),
        chat_id: chat.id,
        role: MessageRole::User,
        body: "Why does the Acme invoice job fail?".into(),
        created_at: chrono::Utc::now(),
    })
    .await
    .unwrap();
    db.pause_queue(
        chat.id,
        Some("The agent completed without an assistant response"),
    )
    .await
    .unwrap();
    let id = chat.id.to_string();
    let sources = Arc::new(Sources {
        events: vec![json!({
            "at": "2026-12-01T10:00:00Z",
            "chat": id,
            "source": "claude",
            "kind": "frame",
            "facts": {"type": "result", "before_own_input": true},
            "detail": "secret stderr from /Users/me/acme",
        })],
        ..Default::default()
    });
    let model = Arc::new(Model {
        report: "The ACME BILLING OUTAGE chat in /Users/me/acme-api failed.".into(),
        sent: Mutex::new(None),
    });
    let service = DiagnosticsService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        sources.clone(),
        model.clone(),
    )
    .with_app_context(db.clone(), db.clone());

    let error = service
        .gather(GatherLogsInput {
            chat_id: chat.id,
            settings: settings(None),
            private_terms: vec![],
        })
        .await
        .unwrap_err();
    assert!(matches!(error, GatherLogsError::ModelRequired));

    let saved = service
        .gather(GatherLogsInput {
            chat_id: chat.id,
            settings: settings(Some("claude-test")),
            private_terms: vec!["/Users/me/acme-api".into()],
        })
        .await
        .unwrap();
    assert!(saved.to_string_lossy().ends_with(".zip"));

    // The model alone receives free text: the paused reason, messages, and event details.
    let sent = model.sent.lock().unwrap().take().unwrap();
    assert_eq!(sent.settings.model.as_deref(), Some("claude-test"));
    assert_eq!(sent.instructions, GATHER_LOGS_INSTRUCTIONS);
    let evidence: Value = serde_json::from_str(&sent.text).unwrap();
    assert_eq!(
        evidence["queue"]["paused_reason"],
        "The agent completed without an assistant response"
    );
    assert_eq!(
        evidence["messages"][0]["text"],
        "Why does the Acme invoice job fail?"
    );
    assert_eq!(
        evidence["app_events"][0]["detail"],
        "secret stderr from /Users/me/acme"
    );
    assert_eq!(
        evidence["provider_session_log_tail"][0]["session"],
        "native-1"
    );

    let files = sources.saved.lock().unwrap().clone();
    let file = |name: &str| {
        let bytes = &files.iter().find(|(n, _)| n == name).unwrap().1;
        String::from_utf8(bytes.clone()).unwrap()
    };
    let names: Vec<_> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "README.md",
            "report.md",
            "events.jsonl",
            "settings.json",
            "environment.json"
        ]
    );
    // The chat title and private folder are removed even when the model repeats them.
    assert_eq!(
        file("report.md"),
        "The [redacted] chat in [redacted] failed."
    );
    let event: Value = serde_json::from_str(file("events.jsonl").trim()).unwrap();
    assert_eq!(event["facts"]["before_own_input"], true);
    assert!(event.get("detail").is_none());
    for name in [
        "events.jsonl",
        "settings.json",
        "environment.json",
        "README.md",
    ] {
        let text = file(name).to_lowercase();
        assert!(!text.contains("acme"), "{name} leaked a private name");
    }
    let settings: Value = serde_json::from_str(&file("settings.json")).unwrap();
    assert_eq!(settings["model"], "claude-test");
    assert_eq!(settings["queue"]["paused"], true);
    // The app toggles and the chat's link relation, so a bundle shows whether the tools were on.
    assert_eq!(settings["linked_chats_enabled"], false);
    assert_eq!(settings["scheduled_tasks_enabled"], false);
    assert_eq!(settings["link_relation"], "none");
    let environment: Value = serde_json::from_str(&file("environment.json")).unwrap();
    assert_eq!(environment["app_version"], "test");
}
