//! Exercise a persisted Gemini choice through the production conversation preflight.
#![cfg(unix)]
mod sqlite;

use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::AgentRouter;
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::sync::mpsc;

#[tokio::test]
async fn a_saved_effort_survives_refresh_and_cold_model_discovery() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().canonicalize().unwrap();
    let executable = workspace.join("agy");
    std::fs::write(
        &executable,
        include_str!("../../infrastructure/tests/fixtures/gemini_agent.py"),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let db = sqlite::store(&workspace.join("chats.sqlite3")).await;
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let mut preferences = ChatPreferences {
        execution: ExecutionSettings {
            provider: Provider::Gemini,
            model: Some("gemini-hydrogen".into()),
            effort: Some("high".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    db.save_preferences(chat, &preferences).await.unwrap();
    let service = |router| {
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            router,
            workspace.clone(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_accepted_input_writes(db.clone())
    };
    let connect =
        || AgentRouter::configured(|provider| (executable.clone(), provider == Provider::Gemini));
    let send = |prompt: &str| SendTurnInput {
        skills: vec![],
        chat_id: chat,
        prompt: prompt.to_owned(),
        attachments: vec![],
        retry_of: None,
        follow_up: false,
    };

    let router = connect();
    let first = service(router.clone());
    let (events, _updates) = mpsc::unbounded_channel();
    let (_respond, responses) = mpsc::unbounded_channel();
    tokio::time::timeout(
        Duration::from_secs(10),
        first.send_turn(send("first"), events, responses),
    )
    .await
    .unwrap()
    .unwrap();
    let refreshed = router.refresh(Provider::Gemini).await.unwrap();
    let hydrogen = refreshed
        .models
        .iter()
        .find(|model| model.id == "gemini-hydrogen")
        .unwrap();
    assert!(!hydrogen.efforts_known);
    assert!(hydrogen.efforts.iter().any(|effort| effort == "high"));

    // A relaunched app starts with no learned effort list at all.
    drop(first);
    let cold = service(connect());
    let (events, _updates) = mpsc::unbounded_channel();
    let (_respond, responses) = mpsc::unbounded_channel();
    tokio::time::timeout(
        Duration::from_secs(10),
        cold.send_turn(send("second"), events, responses),
    )
    .await
    .unwrap()
    .unwrap();
    let rpc = std::fs::read_to_string(workspace.join("rpc.log")).unwrap();
    assert_eq!(rpc.matches("\"value\": \"high\"").count(), 2);
    assert!(rpc.contains("\"method\": \"session/resume\""));

    // Once the ambient catalog is unknown again, the provider still declines a
    // value it has never offered, before the prompt reaches the native session.
    preferences = db.preferences(chat).await.unwrap();
    preferences.execution.effort = Some("unsupported".into());
    db.save_preferences(chat, &preferences).await.unwrap();
    let fresh = service(connect());
    let (events, _updates) = mpsc::unbounded_channel();
    let (_respond, responses) = mpsc::unbounded_channel();
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        fresh.send_turn(send("must not send"), events, responses),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Gemini does not offer thought_level")
    );
    assert!(
        !std::fs::read_to_string(workspace.join("rpc.log"))
            .unwrap()
            .contains("must not send")
    );
}
