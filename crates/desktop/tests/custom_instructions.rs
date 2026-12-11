use async_trait::async_trait;
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::mpsc;
use uuid::Uuid;

fn custom(text: &str) -> CustomInstructions {
    CustomInstructions {
        enabled: true,
        text: text.into(),
    }
}

async fn database() -> (tempfile::TempDir, Arc<SqliteChatStore>) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("instructions.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    (temp, db)
}

fn instruction_service(db: &Arc<SqliteChatStore>) -> Arc<InstructionService> {
    Arc::new(InstructionService::new(db.clone(), db.clone(), db.clone()))
}

#[tokio::test]
async fn settings_are_scoped_durable_and_cannot_resurrect_a_removed_project() {
    let (temp, db) = database().await;
    let service = instruction_service(&db);
    let project = Project {
        id: Uuid::new_v4(),
        name: "Writing".into(),
        folder: None,
    };
    db.save_project(&project).await.unwrap();
    let mut settings = AppSettings {
        instructions: custom("Use plain language."),
        ..Default::default()
    };
    SettingsService::new(db.clone(), db.clone())
        .save(&settings)
        .await
        .unwrap();
    service
        .save_project(
            project.id,
            &custom("Prefer British spelling.\nKeep the examples."),
        )
        .await
        .unwrap();
    let snapshot = service.resolve(Some(project.id)).await.unwrap();
    assert!(snapshot.text.contains("Use plain language."));
    assert!(snapshot.text.contains("British spelling"));
    assert!(service.resolve(None).await.unwrap().project.is_empty());
    let reopened = Arc::new(SqliteChatStore::new(
        open_existing(&temp.path().join("instructions.sqlite3"))
            .await
            .unwrap(),
    ));
    assert_eq!(
        instruction_service(&reopened)
            .resolve(Some(project.id))
            .await
            .unwrap(),
        snapshot
    );
    settings.instructions.enabled = false;
    db.save_app_settings(&settings).await.unwrap();
    assert!(
        service
            .resolve(Some(project.id))
            .await
            .unwrap()
            .global
            .is_empty()
    );
    // With no preferences, only the app's own guidance remains.
    let bare = service.resolve(None).await.unwrap();
    assert_eq!(
        (bare.app.as_str(), bare.text.as_str()),
        (TASK_LIST_GUIDANCE, TASK_LIST_GUIDANCE)
    );
    assert!(bare.fingerprint.is_some());
    let too_long = custom(&"é".repeat(MAX_INSTRUCTION_BYTES));
    assert!(matches!(
        service.save_project(project.id, &too_long).await,
        Err(SaveProjectInstructionsError::InvalidInstructions)
    ));
    db.remove_project(project.id).await.unwrap();
    assert!(matches!(
        service
            .save_project(project.id, &custom("Do not recreate"))
            .await,
        Err(SaveProjectInstructionsError::ProjectNotFound)
    ));
    assert!(db.list_projects().await.unwrap().is_empty());
}

#[derive(Default)]
struct Agent {
    requests: Mutex<Vec<ExecutionRequest>>,
    fail: AtomicBool,
}
#[async_trait]
impl ExecutionAdapter for Agent {
    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        Ok(ProviderCapabilities {
            provider,
            models: vec![ModelCapability {
                id: "test".into(),
                label: "Test".into(),
                efforts: vec![],
                default_effort: None,
                images: false,
                is_default: true,
            }],
        })
    }
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        let binding = request.binding.clone().unwrap_or(ExecutionBinding {
            adapter_key: request.settings.provider.key().into(),
            native_session_id: Uuid::new_v4().to_string(),
            instructions_fingerprint: None,
        });
        self.requests.lock().unwrap().push(request);
        let _ = events.send(ExecutionEvent::BindingEstablished(binding));
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err(ExecutionError::new("synthetic failure"));
        }
        let _ = events.send(ExecutionEvent::TextDelta("Answer".into()));
        Ok(())
    }
}

async fn send(
    service: &ConversationService,
    chat: Uuid,
    retry: Option<Uuid>,
) -> Result<(), SendMessageError> {
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_responses, receiver) = mpsc::unbounded_channel();
    service
        .send_turn(
            SendTurnInput {
                follow_up: false,
                skills: Vec::new(),
                chat_id: chat,
                prompt: "Original user message".into(),
                attachments: vec![],
                retry_of: retry,
            },
            tx,
            receiver,
        )
        .await
}

#[tokio::test]
async fn edits_clearing_and_retries_use_the_correct_snapshot_and_native_session() {
    let (temp, db) = database().await;
    let instructions = instruction_service(&db);
    let agent = Arc::new(Agent::default());
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    )
    .with_workspace(db.clone(), db.clone())
    .with_settings(db.clone())
    .with_instructions(instructions.clone(), db.clone());
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let mut settings = AppSettings {
        instructions: custom("First preference"),
        ..Default::default()
    };
    db.save_app_settings(&settings).await.unwrap();
    send(&service, chat, None).await.unwrap();
    send(&service, chat, None).await.unwrap();
    settings.instructions = custom("Changed preference");
    db.save_app_settings(&settings).await.unwrap();
    agent.fail.store(true, Ordering::SeqCst);
    assert!(send(&service, chat, None).await.is_err());
    let original = db.list_messages(chat).await.unwrap().last().unwrap().id;
    let original_snapshot = instructions.for_retry(chat, original).await.unwrap();
    settings.instructions = custom("Later preference");
    db.save_app_settings(&settings).await.unwrap();
    send(&service, chat, Some(original)).await.unwrap();
    assert_eq!(
        instructions.for_retry(chat, original).await.unwrap(),
        original_snapshot
    );
    send(&service, chat, None).await.unwrap();
    settings.instructions.enabled = false;
    db.save_app_settings(&settings).await.unwrap();
    send(&service, chat, None).await.unwrap();
    send(&service, chat, None).await.unwrap();
    {
        let requests = agent.requests.lock().unwrap();
        assert!(requests[0].binding.is_none());
        assert!(requests[1].binding.is_some());
        assert!(requests[2].binding.is_none());
        assert!(requests[3].binding.is_none());
        assert_eq!(requests[3].instructions, original_snapshot);
        assert!(requests[4].binding.is_none());
        assert!(requests[4].instructions.text.contains("Later preference"));
        assert!(requests[5].binding.is_none());
        assert_eq!(requests[5].instructions.text, TASK_LIST_GUIDANCE);
        assert!(requests[6].binding.is_some());
        assert!(requests[2].prior_context.is_some());
    }
    assert!(
        db.list_messages(chat)
            .await
            .unwrap()
            .iter()
            .all(|m| !m.body.contains("preference"))
    );
}

#[tokio::test]
async fn failed_snapshot_recording_rolls_back_the_user_message_before_execution() {
    let (temp, db) = database().await;
    let agent = Arc::new(Agent::default());
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    sqlx::query("CREATE TRIGGER fail_instruction_turn BEFORE INSERT ON turns BEGIN SELECT RAISE(ABORT, 'snapshot failure'); END;").execute(db.pool()).await.unwrap();
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    )
    .with_instructions(instruction_service(&db), db.clone());
    assert!(send(&service, chat, None).await.is_err());
    assert!(db.list_messages(chat).await.unwrap().is_empty());
    assert!(agent.requests.lock().unwrap().is_empty());
}

/// A turn's snapshot as stored before the app had instructions of its own.
const SNAPSHOT_WITHOUT_APP: &str =
    r#"{"version":1,"global":"g","project":"","project_id":null,"text":"t","fingerprint":"f"}"#;

/// A chat whose one user message carries [`SNAPSHOT_WITHOUT_APP`], and that message.
async fn message_recorded_without_app(
    db: &Arc<SqliteChatStore>,
    folder: &std::path::Path,
) -> (Uuid, Uuid) {
    let agent = Arc::new(Agent::default());
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        folder.into(),
    )
    .with_instructions(instruction_service(db), db.clone());
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    agent.fail.store(true, Ordering::SeqCst);
    assert!(send(&service, chat, None).await.is_err());
    let message = db.list_messages(chat).await.unwrap()[0].id;
    let changed = sqlx::query("UPDATE turns SET instructions = ?")
        .bind(SNAPSHOT_WITHOUT_APP)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    (chat, message)
}

fn recorded_without_app() -> InstructionSnapshot {
    InstructionSnapshot {
        version: 1,
        global: "g".into(),
        text: "t".into(),
        fingerprint: Some("f".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_snapshot_stored_without_app_instructions_still_loads() {
    let (temp, db) = database().await;
    let (chat, message) = message_recorded_without_app(&db, temp.path()).await;
    let instructions = instruction_service(&db);
    assert_eq!(
        db.message_instructions(chat, message).await.unwrap(),
        Some(recorded_without_app())
    );
    assert_eq!(
        instructions.for_message(chat, message).await.unwrap(),
        Some(recorded_without_app())
    );
    // A retry gains the app's guidance ahead of the stored preferences.
    let retried = instructions.for_retry(chat, message).await.unwrap();
    assert_eq!(retried.app, TASK_LIST_GUIDANCE);
    assert_eq!(retried.text, format!("{TASK_LIST_GUIDANCE}t"));
    assert_ne!(retried.fingerprint, recorded_without_app().fingerprint);
}

#[tokio::test]
async fn retrying_such_a_message_with_the_run_button_on_adds_the_guidance() {
    let (temp, db) = database().await;
    let (chat, message) = message_recorded_without_app(&db, temp.path()).await;
    db.save_app_settings(&AppSettings {
        run_commands_enabled: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let retried = instruction_service(&db)
        .for_retry(chat, message)
        .await
        .unwrap();
    assert_eq!(
        retried.app,
        format!("{TASK_LIST_GUIDANCE}{RUN_BUTTON_GUIDANCE}")
    );
    assert_eq!(
        retried.text,
        format!("{TASK_LIST_GUIDANCE}{RUN_BUTTON_GUIDANCE}t")
    );
    assert_eq!(retried.global, "g");
    assert!(retried.fingerprint.is_some());
    assert_ne!(retried.fingerprint, recorded_without_app().fingerprint);
}

#[tokio::test]
async fn the_run_button_setting_adds_guidance_apart_from_the_saved_preferences() {
    let (temp, db) = database().await;
    let instructions = instruction_service(&db);
    let agent = Arc::new(Agent::default());
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    )
    .with_workspace(db.clone(), db.clone())
    .with_settings(db.clone())
    .with_instructions(instructions.clone(), db.clone());
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let mut settings = AppSettings::default();
    db.save_app_settings(&settings).await.unwrap();
    // Off: only the task-list guidance is added.
    send(&service, chat, None).await.unwrap();
    send(&service, chat, None).await.unwrap();
    // On: a new session, then reused.
    settings.run_commands_enabled = true;
    db.save_app_settings(&settings).await.unwrap();
    send(&service, chat, None).await.unwrap();
    send(&service, chat, None).await.unwrap();
    // Beside saved preferences, which stay as the user wrote them.
    settings.instructions = custom("Be brief.");
    db.save_app_settings(&settings).await.unwrap();
    send(&service, chat, None).await.unwrap();
    // Off again: the task-list guidance, then exactly what the preferences compose to.
    settings.run_commands_enabled = false;
    db.save_app_settings(&settings).await.unwrap();
    send(&service, chat, None).await.unwrap();
    {
        let requests = agent.requests.lock().unwrap();
        let sent: Vec<_> = requests.iter().map(|r| &r.instructions).collect();
        let both = format!("{TASK_LIST_GUIDANCE}{RUN_BUTTON_GUIDANCE}");
        assert_eq!(sent[0].text, TASK_LIST_GUIDANCE);
        assert!(sent[0].fingerprint.is_some());
        assert_eq!(sent[2].text, both);
        assert!(sent[2].fingerprint.is_some());
        assert!(sent[2].global.is_empty());
        assert!(sent[4].text.starts_with(&both));
        assert!(sent[4].text.ends_with("## Global preferences\nBe brief.\n"));
        assert_eq!(sent[4].global, "Be brief.");
        assert_ne!(sent[4].fingerprint, sent[2].fingerprint);
        let alone = compose_instructions(&settings.instructions, &Default::default(), None);
        assert_eq!(sent[5].text, format!("{TASK_LIST_GUIDANCE}{}", alone.text));
        assert_eq!(sent[5].global, alone.global);
        assert!(!alone.text.contains("Run button"));
        let resumed: Vec<_> = requests.iter().map(|r| r.binding.is_some()).collect();
        assert_eq!(resumed, [false, true, false, true, false, false]);
    }
    assert_eq!(
        db.app_settings().await.unwrap().instructions,
        custom("Be brief.")
    );
}

#[tokio::test]
async fn a_retry_keeps_its_preferences_and_follows_the_run_button_setting() {
    let (temp, db) = database().await;
    let agent = Arc::new(Agent::default());
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    )
    .with_settings(db.clone())
    .with_instructions(instruction_service(&db), db.clone());
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let mut settings = AppSettings {
        instructions: custom("Original preference"),
        run_commands_enabled: true,
        ..Default::default()
    };
    db.save_app_settings(&settings).await.unwrap();
    agent.fail.store(true, Ordering::SeqCst);
    assert!(send(&service, chat, None).await.is_err());
    let failed = db.list_messages(chat).await.unwrap().last().unwrap().id;
    settings.instructions = custom("Later preference");
    for enabled in [false, true] {
        settings.run_commands_enabled = enabled;
        db.save_app_settings(&settings).await.unwrap();
        send(&service, chat, Some(failed)).await.unwrap();
    }
    let requests = agent.requests.lock().unwrap();
    let [first, off, on] = &requests[..] else {
        panic!("three attempts");
    };
    assert!(
        first
            .instructions
            .text
            .starts_with(&format!("{TASK_LIST_GUIDANCE}{RUN_BUTTON_GUIDANCE}"))
    );
    assert!(!off.instructions.text.contains("Run button"));
    assert!(off.instructions.text.contains("Original preference"));
    assert_ne!(off.instructions.fingerprint, first.instructions.fingerprint);
    assert_eq!(on.instructions, first.instructions);
}

#[tokio::test]
async fn a_new_message_follows_a_reply_stamped_at_or_after_the_present() {
    let (temp, db) = database().await;
    let agent = Arc::new(Agent::default());
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    );
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    // A reply is stamped after its prompt, so a quick next message can share its
    // millisecond. A reply further ahead makes that certain.
    let reply = db
        .append_message(NewMessage {
            id: Uuid::new_v4(),
            chat_id: chat,
            role: MessageRole::Assistant,
            body: "Earlier reply".into(),
            created_at: std::time::SystemTime::now()
                .checked_add(std::time::Duration::from_secs(60))
                .unwrap()
                .into(),
        })
        .await
        .unwrap();
    agent.fail.store(true, Ordering::SeqCst);
    assert!(send(&service, chat, None).await.is_err());
    let messages = db.list_messages(chat).await.unwrap();
    assert_eq!(messages[0].id, reply.id);
    assert_eq!(messages[1].role, MessageRole::User);
    assert!(messages[1].created_at > reply.created_at);
}

#[tokio::test]
#[ignore = "Requires authenticated Codex and Claude CLIs; set SMALLER_TALK_LIVE=1"]
async fn authenticated_instructions_resume_edit_clear_and_plan_both_providers() {
    use smaller_talk_infrastructure::{AgentRouter, ClaudeAdapter, CodexAdapter};
    use std::time::Duration;
    assert_eq!(std::env::var("SMALLER_TALK_LIVE").as_deref(), Ok("1"));
    for provider in [Provider::Codex, Provider::Claude] {
        let (temp, db) = database().await;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let router = AgentRouter::new(CodexAdapter::new("codex"), ClaudeAdapter::new("claude"));
        let caps = router.capabilities(provider).await.unwrap();
        let model = caps
            .models
            .iter()
            .find(|m| m.id.contains("luna") || m.id.contains("haiku"))
            .unwrap_or(&caps.models[0]);
        let instructions = instruction_service(&db);
        let project = Project {
            id: Uuid::new_v4(),
            name: "Synthetic instruction test".into(),
            folder: Some(workspace.clone()),
        };
        db.save_project(&project).await.unwrap();
        let chat = ChatService::new(db.clone(), db.clone())
            .create_empty_chat()
            .await
            .unwrap()
            .id;
        let mut prefs = ChatPreferences {
            project_id: Some(project.id.to_string()),
            execution: ExecutionSettings {
                provider,
                model: Some(model.id.clone()),
                effort: model.efforts.iter().find(|e| *e == "low").cloned(),
                plan_mode: true,
                permissions: Default::default(),
            },
            ..Default::default()
        };
        WorkspaceService::new(db.clone(), db.clone())
            .save_preferences(chat, prefs.clone())
            .await
            .unwrap();
        let mut settings = AppSettings {
            instructions: custom("Include G_ACTIVE in every final answer."),
            ..Default::default()
        };
        db.save_app_settings(&settings).await.unwrap();
        instructions
            .save_project(
                project.id,
                &custom("Include P_ALPHA in every final answer."),
            )
            .await
            .unwrap();
        let service = Arc::new(
            ConversationService::new(
                db.clone(),
                db.clone(),
                db.clone(),
                db.clone(),
                router,
                workspace.clone(),
            )
            .with_workspace(db.clone(), db.clone())
            .with_settings(db.clone())
            .with_instructions(instructions.clone(), db.clone()),
        );
        let mut bindings = Vec::new();
        for index in 0..4 {
            if index == 2 {
                instructions
                    .save_project(project.id, &custom("Include P_BETA in every final answer."))
                    .await
                    .unwrap();
                prefs = db.preferences(chat).await.unwrap();
                prefs.execution.plan_mode = false;
                WorkspaceService::new(db.clone(), db.clone())
                    .save_preferences(chat, prefs.clone())
                    .await
                    .unwrap();
            }
            if index == 3 {
                settings.instructions.enabled = false;
                db.save_app_settings(&settings).await.unwrap();
                instructions
                    .save_project(project.id, &CustomInstructions::default())
                    .await
                    .unwrap();
            }
            let (output, mut events) = mpsc::unbounded_channel();
            let (responses, receiver) = mpsc::unbounded_channel();
            let service = service.clone();
            let task = tokio::spawn(async move {
                service.send_turn(SendTurnInput {
            follow_up: false,
            skills: Vec::new(), chat_id: chat, prompt: if index == 3 { "Do not use tools or change files. Reply with exactly: done" } else { "Do not use tools or change files. Give a very short greeting using the currently active saved preferences." }.into(), attachments: vec![], retry_of: None }, output, receiver).await
            });
            let answer = tokio::time::timeout(Duration::from_secs(120), async {
                let mut answer = String::new();
                while let Some(event) = events.recv().await {
                    match event {
                        ConversationEvent::AssistantDelta { delta, .. } => answer.push_str(&delta),
                        ConversationEvent::AssistantSnapshot { text, .. } => answer = text,
                        ConversationEvent::Interaction { interaction, .. } => {
                            let _ = responses.send(InteractionResponse {
                                id: interaction.id,
                                approved: false,
                                ..Default::default()
                            });
                        }
                        _ => {}
                    }
                }
                task.await.unwrap().unwrap();
                answer
            })
            .await
            .unwrap();
            println!("{} turn {}: {}", provider.label(), index, answer.trim());
            if index < 3 {
                assert!(answer.contains("G_ACTIVE"));
                assert!(answer.contains(if index < 2 { "P_ALPHA" } else { "P_BETA" }));
            } else {
                assert_eq!(answer.trim(), "done");
            }
            bindings.push(
                db.find_chat(chat)
                    .await
                    .unwrap()
                    .unwrap()
                    .binding
                    .unwrap()
                    .native_session_id,
            );
        }
        assert_eq!(bindings[0], bindings[1]);
        assert_ne!(bindings[1], bindings[2]);
        assert_ne!(bindings[2], bindings[3]);
        assert_eq!(std::fs::read_dir(workspace).unwrap().count(), 0);
    }
}
