use async_trait::async_trait;
use smaller_talk_application::*;
use smaller_talk_database::{
    SqliteChatStore, create_empty_database, migrate_existing, needs_setup, open_existing,
};
use smaller_talk_domain::*;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use uuid::Uuid;

async fn store(path: &std::path::Path) -> Arc<SqliteChatStore> {
    create_empty_database(path).await.unwrap();
    migrate_existing(path).await.unwrap();
    Arc::new(SqliteChatStore::new(open_existing(path).await.unwrap()))
}

#[tokio::test]
async fn packaged_setup_rejects_an_unsuccessful_migration() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    sqlx::query("UPDATE _sqlx_migrations SET success = FALSE WHERE version = 1")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert!(matches!(
        needs_setup(&path).await,
        Err(smaller_talk_database::DatabaseSetupError::Migration(
            sqlx::migrate::MigrateError::Dirty(1)
        ))
    ));
}

#[tokio::test]
async fn workspace_migration_preserves_legacy_history_and_bindings() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("old.sqlite3");
    assert!(needs_setup(&path).await.unwrap());
    assert!(!path.exists());
    create_empty_database(&path).await.unwrap();
    assert!(needs_setup(&path).await.unwrap());
    let migrations = temp.path().join("migrations");
    std::fs::create_dir(&migrations).unwrap();
    std::fs::write(
        migrations.join("0001_create_chat_history.sql"),
        include_str!("../../database/migrations/0001_create_chat_history.sql"),
    )
    .unwrap();
    let pool = open_existing(&path).await.unwrap();
    sqlx::migrate::Migrator::new(migrations.as_path())
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let old = SqliteChatStore::new(pool.clone());
    let chat_id = Uuid::new_v4();
    sqlx::query("INSERT INTO chats (id, title, created_at, adapter_key, native_session_id) VALUES (?, 'Legacy', 0, 'codex', 'old-native-session')")
        .bind(chat_id.to_string()).execute(&pool).await.unwrap();
    old.append_message(NewMessage {
        id: Uuid::new_v4(),
        chat_id,
        role: MessageRole::User,
        body: "Saved before the upgrade".into(),
        created_at: chrono::Utc::now(),
    })
    .await
    .unwrap();
    pool.close().await;
    assert!(needs_setup(&path).await.unwrap());
    migrate_existing(&path).await.unwrap();
    assert!(!needs_setup(&path).await.unwrap());
    let upgraded = SqliteChatStore::new(open_existing(&path).await.unwrap());
    assert_eq!(
        upgraded
            .find_chat(chat_id)
            .await
            .unwrap()
            .unwrap()
            .binding
            .unwrap()
            .native_session_id,
        "old-native-session"
    );
    assert_eq!(
        upgraded.list_messages(chat_id).await.unwrap()[0].body,
        "Saved before the upgrade"
    );
    assert!(upgraded.list_projects().await.unwrap().is_empty());
    assert_eq!(
        upgraded.preferences(chat_id).await.unwrap(),
        ChatPreferences::default()
    );
}

#[tokio::test]
async fn projects_search_drafts_attachments_and_tabs_survive_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    let db = store(&path).await;
    let chats = ChatService::new(db.clone(), db.clone());
    let workspace = WorkspaceService::new(db.clone(), db.clone());
    let chat = chats.create_empty_chat().await.unwrap();
    let chat = chats
        .rename_chat(chat.id, "Memory discussion".into())
        .await
        .unwrap();
    let project = workspace
        .save_project(Project {
            id: Uuid::new_v4(),
            name: "Research Café".into(),
            folder: Some(temp.path().into()),
        })
        .await
        .unwrap();
    workspace
        .save_preferences(
            chat.id,
            ChatPreferences {
                project_id: Some(project.id.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let message = db
        .append_message(NewMessage {
            id: Uuid::new_v4(),
            chat_id: chat.id,
            role: MessageRole::User,
            body: "A literal 100%_needle and École".into(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let file = Attachment {
        id: Uuid::new_v4().to_string(),
        name: "context.txt".into(),
        path: temp.path().join("stored.txt"),
        mime_type: "text/plain".into(),
        byte_len: 7,
        preview_path: None,
    };
    db.save_message_attachments(message.id, std::slice::from_ref(&file))
        .await
        .unwrap();
    let draft = Draft {
        panel_context: vec![smaller_talk_domain::PanelContext {
            id: "item".into(),
            source: "Fixture".into(),
            title: "Example".into(),
            text: "saved snapshot".into(),
        }],
        skills: Vec::new(),
        text: "unfinished 🦀".into(),
        attachments: vec![file.clone()],
        selection_start: 0,
        selection_end: 10,
    };
    db.save_draft(chat.id, &draft).await.unwrap();
    let session = SessionState {
        navigation: Default::default(),
        pane_layout: Some(PaneLayout {
            focused: 2,
            root: PaneNode::Split {
                id: 1,
                axis: PaneAxis::Row,
                ratio: 0.4,
                first: Box::new(PaneNode::Pane {
                    id: 0,
                    chat: Some(chat.id),
                }),
                second: Box::new(PaneNode::Pane { id: 2, chat: None }),
            },
        }),
        open_tabs: vec![chat.id.to_string()],
        active_tab: Some(chat.id.to_string()),
        sidebar_collapsed: true,
        scroll_positions: [(chat.id.to_string(), (3, 42.))].into_iter().collect(),
        new_chat: None,
    };
    db.save_session(&session).await.unwrap();
    for query in ["MEMORY", "research", "100%_needle", "CAFÉ", "éCOLE"] {
        assert_eq!(db.search(query).await.unwrap()[0].chat_id, chat.id);
    }
    assert_eq!(
        db.search("100%_needle").await.unwrap()[0].message_id,
        Some(message.id)
    );
    assert!(db.search("not%_a_wildcard").await.unwrap().is_empty());
    assert!(db.search("'").await.unwrap().is_empty());
    db.pool().close().await;
    let reopened = SqliteChatStore::new(open_existing(&path).await.unwrap());
    assert_eq!(reopened.draft(chat.id).await.unwrap(), draft);
    assert_eq!(reopened.session().await.unwrap(), session);
    assert_eq!(
        reopened.message_attachments(chat.id).await.unwrap(),
        vec![(message.id, file.clone())]
    );
    assert!(
        reopened
            .attachment_references()
            .await
            .unwrap()
            .contains(&file.path)
    );
    let workspace = WorkspaceService::new(Arc::new(reopened.clone()), Arc::new(reopened.clone()));
    workspace.remove_project(project.id).await.unwrap();
    assert!(
        reopened
            .preferences(chat.id)
            .await
            .unwrap()
            .project_id
            .is_none()
    );
    assert!(reopened.find_chat(chat.id).await.unwrap().is_some());
    assert_eq!(reopened.list_messages(chat.id).await.unwrap().len(), 1);
}

#[derive(Default)]
struct RecordingAgent {
    requests: Mutex<Vec<ExecutionRequest>>,
    fail_once: std::sync::atomic::AtomicBool,
}
#[async_trait]
impl ExecutionAdapter for RecordingAgent {
    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        Ok(ProviderCapabilities {
            provider,
            models: vec![ModelCapability {
                id: format!("{}-model", provider.key()),
                label: "Fixture".into(),
                efforts: vec!["low".into()],
                efforts_known: true,
                default_effort: Some("low".into()),
                images: true,
                is_default: true,
            }],
        })
    }
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        self.requests.lock().unwrap().push(request.clone());
        let _ = events.send(ExecutionEvent::BindingEstablished(ExecutionBinding {
            instructions_fingerprint: None,
            adapter_key: request.settings.provider.key().into(),
            native_session_id: Uuid::new_v4().to_string(),
        }));
        if self
            .fail_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ExecutionError::new("Connection lost"));
        }
        let _ = events.send(ExecutionEvent::TextDelta(format!(
            "{} answered {}",
            request.settings.provider.label(),
            request.prompt
        )));
        Ok(())
    }
}
fn conversation(
    db: &Arc<SqliteChatStore>,
    agent: Arc<dyn ExecutionAdapter>,
    workspace: PathBuf,
) -> ConversationService {
    ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent,
        workspace,
    )
    .with_workspace(db.clone(), db.clone())
}
async fn send(
    service: &ConversationService,
    id: Uuid,
    text: &str,
    retry: Option<Uuid>,
) -> Result<(), SendMessageError> {
    let (output, _events) = mpsc::unbounded_channel();
    let (_, answers) = mpsc::unbounded_channel();
    service
        .send_turn(
            SendTurnInput {
                follow_up: false,
                skills: Vec::new(),
                chat_id: id,
                prompt: text.into(),
                attachments: vec![],
                retry_of: retry,
            },
            output,
            answers,
        )
        .await
}

#[tokio::test]
async fn provider_and_folder_changes_transfer_visible_context_once() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("chats.sqlite3")).await;
    let agent = Arc::new(RecordingAgent::default());
    let service = conversation(&db, agent.clone(), temp.path().into());
    let chats = ChatService::new(db.clone(), db.clone());
    let workspace = WorkspaceService::new(db.clone(), db.clone());
    let id = chats.create_empty_chat().await.unwrap().id;
    send(&service, id, "Remember amber", None).await.unwrap();
    send(&service, id, "Same provider", None).await.unwrap();
    let mut prefs = db.preferences(id).await.unwrap();
    prefs.execution.provider = Provider::Claude;
    workspace.save_preferences(id, prefs).await.unwrap();
    send(&service, id, "Continue in Claude", None)
        .await
        .unwrap();
    let mut prefs = db.preferences(id).await.unwrap();
    prefs.execution.provider = Provider::Codex;
    workspace.save_preferences(id, prefs).await.unwrap();
    send(&service, id, "Return to Codex", None).await.unwrap();
    let folder = temp.path().join("other");
    std::fs::create_dir(&folder).unwrap();
    let project = workspace
        .save_project(Project {
            id: Uuid::new_v4(),
            name: "Other folder".into(),
            folder: Some(folder.clone()),
        })
        .await
        .unwrap();
    let mut prefs = db.preferences(id).await.unwrap();
    prefs.project_id = Some(project.id.to_string());
    workspace.save_preferences(id, prefs).await.unwrap();
    send(&service, id, "Use the project folder", None)
        .await
        .unwrap();
    {
        let requests = agent.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        assert!(requests[0].binding.is_none());
        assert!(requests[0].prior_context.is_none());
        assert!(requests[1].binding.is_some());
        assert!(requests[1].prior_context.is_none());
        for request in &requests[2..] {
            assert!(request.binding.is_none());
            assert!(
                request
                    .prior_context
                    .as_ref()
                    .unwrap()
                    .contains("Remember amber")
            );
        }
        assert!(
            !requests[2]
                .prior_context
                .as_ref()
                .unwrap()
                .contains("Continue in Claude")
        );
        assert!(
            requests[3]
                .prior_context
                .as_ref()
                .unwrap()
                .contains("Claude answered")
        );
        assert_eq!(requests[4].workspace, folder.canonicalize().unwrap());
        assert_eq!(requests[0].settings.model.as_deref(), Some("codex-model"));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM turns WHERE status = 'completed'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 5);
    assert_eq!(db.list_messages(id).await.unwrap().len(), 10);
}

#[tokio::test]
async fn retry_after_failure_reuses_the_user_message_and_starts_fresh() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("chats.sqlite3")).await;
    let agent = Arc::new(RecordingAgent::default());
    agent
        .fail_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let service = conversation(&db, agent.clone(), temp.path().into());
    let id = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    assert!(
        send(&service, id, "Retry this exact prompt", None)
            .await
            .is_err()
    );
    let user = db.list_messages(id).await.unwrap()[0].clone();
    send(&service, id, &user.body, Some(user.id)).await.unwrap();
    assert_eq!(db.list_messages(id).await.unwrap().len(), 2);
    let requests = agent.requests.lock().unwrap();
    assert!(requests[1].binding.is_none());
    assert_eq!(
        requests[1]
            .full_prompt()
            .matches("Retry this exact prompt")
            .count(),
        1
    );
}

struct GatedAgent {
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}
#[async_trait]
impl ExecutionAdapter for GatedAgent {
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        self.entered.add_permits(1);
        let permit = self.release.acquire().await.unwrap();
        permit.forget();
        let _ = events.send(ExecutionEvent::TextDelta(format!(
            "Finished {}",
            request.prompt
        )));
        Ok(())
    }
}
#[tokio::test]
async fn separate_chats_execute_concurrently_and_same_chat_rejects_a_second_turn() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("chats.sqlite3")).await;
    let chats = ChatService::new(db.clone(), db.clone());
    let a = chats.create_empty_chat().await.unwrap().id;
    let b = chats.create_empty_chat().await.unwrap().id;
    let agent = Arc::new(GatedAgent {
        entered: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
    });
    let service = Arc::new(ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    ));
    let first = {
        let service = service.clone();
        tokio::spawn(async move { send(&service, a, "A", None).await })
    };
    let second = {
        let service = service.clone();
        tokio::spawn(async move { send(&service, b, "B", None).await })
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        agent.entered.acquire_many(2),
    )
    .await
    .unwrap()
    .unwrap()
    .forget();
    assert!(
        send(&service, a, "duplicate", None)
            .await
            .unwrap_err()
            .to_string()
            .contains("active turn")
    );
    agent.release.add_permits(2);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    assert_eq!(db.list_messages(a).await.unwrap().len(), 2);
    assert_eq!(db.list_messages(b).await.unwrap().len(), 2);
}

#[tokio::test]
async fn search_results_are_bounded_without_treating_query_text_as_operators() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("search.sqlite3")).await;
    let service = ChatService::new(db.clone(), db.clone());
    for _ in 0..60 {
        service.create_empty_chat().await.unwrap();
    }
    assert_eq!(db.search("UNTITLED").await.unwrap().len(), 50);
    assert!(db.search("*").await.unwrap().is_empty());
    assert!(db.search("%_").await.unwrap().is_empty());
}

#[tokio::test]
async fn display_previews_use_first_user_message_without_changing_saved_titles() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("previews.sqlite3")).await;
    let chats = ChatService::new(db.clone(), db.clone());
    let chat = chats.create_empty_chat().await.unwrap();
    for (index, role, body) in [
        (0, MessageRole::Assistant, "Not the title"),
        (1, MessageRole::User, "First question"),
        (2, MessageRole::User, "Later question"),
    ] {
        db.append_message(NewMessage {
            id: Uuid::new_v4(),
            chat_id: chat.id,
            role,
            body: body.into(),
            created_at: chrono::Utc::now() + chrono::Duration::seconds(index),
        })
        .await
        .unwrap();
    }
    assert_eq!(
        db.chat_previews().await.unwrap(),
        vec![(chat.id, "First question".into())]
    );
    assert_eq!(
        db.find_chat(chat.id).await.unwrap().unwrap().title,
        "Untitled"
    );
    chats
        .rename_chat(chat.id, "Chosen name".into())
        .await
        .unwrap();
    assert!(db.chat_previews().await.unwrap().is_empty());
    assert_eq!(
        db.find_chat(chat.id).await.unwrap().unwrap().title,
        "Chosen name"
    );
}

#[tokio::test]
async fn delayed_draft_save_after_chat_deletion_is_ignored() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("chats.sqlite3")).await;
    let chats = ChatService::new(db.clone(), db.clone());
    let deleted = chats.create_empty_chat().await.unwrap();
    let retained = chats.create_empty_chat().await.unwrap();
    let draft = Draft {
        skills: Vec::new(),
        text: "Unsent text".into(),
        ..Draft::default()
    };
    db.save_draft(deleted.id, &draft).await.unwrap();
    db.save_draft(retained.id, &draft).await.unwrap();
    chats.delete_chat(deleted.id).await.unwrap();

    // Tab-close and editor notifications may arrive after the delete completes.
    db.save_draft(deleted.id, &draft).await.unwrap();
    assert!(db.find_chat(deleted.id).await.unwrap().is_none());
    assert_eq!(db.draft(deleted.id).await.unwrap(), Draft::default());
    assert_eq!(db.draft(retained.id).await.unwrap(), draft);
}

/// Claude in Plan mode: establishes a session, then asks to leave Plan mode and waits.
#[derive(Default)]
struct PlanningClaude {
    requests: Mutex<Vec<ExecutionRequest>>,
}
#[async_trait]
impl ExecutionAdapter for PlanningClaude {
    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        RecordingAgent::default().capabilities(provider).await
    }
    async fn execute_interactive(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        mut responses: mpsc::UnboundedReceiver<InteractionResponse>,
    ) -> Result<(), ExecutionError> {
        let run = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        let _ = events.send(ExecutionEvent::BindingEstablished(ExecutionBinding {
            instructions_fingerprint: None,
            adapter_key: "claude".into(),
            native_session_id: request
                .binding
                .as_ref()
                .map(|b| b.native_session_id.clone())
                .unwrap_or_else(|| format!("native-{run}")),
        }));
        if request.settings.plan_mode {
            let _ = events.send(ExecutionEvent::Interaction(Interaction {
                id: "plan".into(),
                title: "Leave Plan mode".into(),
                kind: InteractionKind::LeavePlan {
                    detail: "Use blue".into(),
                },
                deferred: false,
            }));
            responses
                .recv()
                .await
                .ok_or_else(|| ExecutionError::new("No answer to the plan"))?;
        }
        let _ = events.send(ExecutionEvent::TextDelta("Done".into()));
        Ok(())
    }
    async fn execute(
        &self,
        _: ExecutionRequest,
        _: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        unreachable!("turns use execute_interactive")
    }
}

#[tokio::test]
async fn leaving_plan_mode_mid_turn_keeps_the_new_native_session() {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("chats.sqlite3")).await;
    let agent = Arc::new(PlanningClaude::default());
    let service = Arc::new(conversation(&db, agent.clone(), temp.path().into()));
    let workspace = WorkspaceService::new(db.clone(), db.clone());
    let id = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    // A provider change before the first send marks the chat for a fresh session.
    let mut prefs = db.preferences(id).await.unwrap();
    prefs.execution.provider = Provider::Claude;
    prefs.execution.plan_mode = true;
    workspace.save_preferences(id, prefs).await.unwrap();
    assert!(db.preferences(id).await.unwrap().new_session);

    let (output, mut events) = mpsc::unbounded_channel();
    let (answers, responses) = mpsc::unbounded_channel();
    let first = tokio::spawn({
        let service = service.clone();
        async move {
            service
                .send_turn(
                    SendTurnInput {
                        follow_up: false,
                        skills: Vec::new(),
                        chat_id: id,
                        prompt: "Plan it".into(),
                        attachments: vec![],
                        retry_of: None,
                    },
                    output,
                    responses,
                )
                .await
        }
    });
    let mut approved = false;
    while let Some(event) = events.recv().await {
        if let ConversationEvent::Interaction { interaction, .. } = event {
            // The turn recorded its new session before showing the request.
            assert!(!db.preferences(id).await.unwrap().new_session);
            // What the desktop's "Leave Plan mode" approval stores.
            workspace.leave_plan_mode(id).await.unwrap();
            answers
                .send(InteractionResponse {
                    id: interaction.id,
                    approved: true,
                    answers: Default::default(),
                    elicitation: None,
                })
                .unwrap();
            approved = true;
        }
    }
    first.await.unwrap().unwrap();
    assert!(approved);
    let stored = db.preferences(id).await.unwrap();
    assert!(!stored.execution.plan_mode);
    assert!(!stored.new_session);
    assert_eq!(stored.execution.provider, Provider::Claude);
    assert!(stored.binding_workspace.is_some());

    send(&service, id, "Go ahead", None).await.unwrap();
    let requests = agent.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].settings.plan_mode);
    assert_eq!(
        requests[1]
            .binding
            .as_ref()
            .map(|b| b.native_session_id.as_str()),
        Some("native-1"),
        "the follow-up resumes the session the planning turn created"
    );
    assert!(requests[1].prior_context.is_none());
}

/// Applies a "Leave Plan mode" save from another writer (the desktop) once armed. It
/// lands right after the next preferences read, which is inside any reload-then-save
/// window the service opens while recording its session flags.
struct LeavePlanDuringTurn {
    db: Arc<SqliteChatStore>,
    armed: Arc<std::sync::atomic::AtomicBool>,
}
impl LeavePlanDuringTurn {
    async fn leave_plan_if_armed(&self, chat_id: Uuid) {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let mut current = self.db.preferences(chat_id).await.unwrap();
            current.execution.plan_mode = false;
            assert!(self.db.save_preferences(chat_id, &current).await.unwrap());
        }
    }
}
#[async_trait]
impl WorkspaceQueries for LeavePlanDuringTurn {
    async fn project_activity(
        &self,
    ) -> Result<std::collections::BTreeMap<Uuid, chrono::DateTime<chrono::Utc>>, PersistenceError>
    {
        self.db.project_activity().await
    }
    async fn search_scoped(
        &self,
        input: &SearchChatsInput,
    ) -> Result<Vec<SearchHit>, PersistenceError> {
        self.db.search_scoped(input).await
    }
    async fn chat_previews(&self) -> Result<Vec<(Uuid, String)>, PersistenceError> {
        self.db.chat_previews().await
    }
    async fn last_turn(&self, chat_id: Uuid) -> Result<Option<TurnSummary>, PersistenceError> {
        self.db.last_turn(chat_id).await
    }
    async fn accepted_turn_inputs(
        &self,
        chat_id: Uuid,
        original_message_id: Uuid,
    ) -> Result<Vec<Uuid>, PersistenceError> {
        self.db
            .accepted_turn_inputs(chat_id, original_message_id)
            .await
    }
    async fn list_projects(&self) -> Result<Vec<Project>, PersistenceError> {
        self.db.list_projects().await
    }
    async fn preferences(&self, chat_id: Uuid) -> Result<ChatPreferences, PersistenceError> {
        let snapshot = self.db.preferences(chat_id).await?;
        self.leave_plan_if_armed(chat_id).await;
        Ok(snapshot)
    }
    async fn draft(&self, chat_id: Uuid) -> Result<Draft, PersistenceError> {
        self.db.draft(chat_id).await
    }
    async fn session(&self) -> Result<SessionState, PersistenceError> {
        self.db.session().await
    }
    async fn search(&self, query: &str) -> Result<Vec<SearchHit>, PersistenceError> {
        self.db.search(query).await
    }
    async fn message_attachments(
        &self,
        chat_id: Uuid,
    ) -> Result<Vec<(Uuid, Attachment)>, PersistenceError> {
        self.db.message_attachments(chat_id).await
    }
    async fn attachment_references(&self) -> Result<Vec<PathBuf>, PersistenceError> {
        self.db.attachment_references().await
    }
}

/// Arms the concurrent save once the turn is running, then either establishes a
/// session and answers, or fails before any session exists.
struct ArmingAgent {
    armed: Arc<std::sync::atomic::AtomicBool>,
    fail: bool,
    workspace: Mutex<Option<PathBuf>>,
}
#[async_trait]
impl ExecutionAdapter for ArmingAgent {
    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        RecordingAgent::default().capabilities(provider).await
    }
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        *self.workspace.lock().unwrap() = Some(request.workspace.clone());
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        if self.fail {
            return Err(ExecutionError::new("Connection lost"));
        }
        let _ = events.send(ExecutionEvent::BindingEstablished(ExecutionBinding {
            instructions_fingerprint: None,
            adapter_key: request.settings.provider.key().into(),
            native_session_id: Uuid::new_v4().to_string(),
        }));
        let _ = events.send(ExecutionEvent::TextDelta("Planned".into()));
        Ok(())
    }
}

/// Runs one turn in Plan mode while the desktop saves "Leave Plan mode" during it, and
/// returns the stored preferences and the workspace the turn ran in.
async fn turn_with_concurrent_leave_plan(fail: bool) -> (ChatPreferences, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let db = store(&temp.path().join("chats.sqlite3")).await;
    let id = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let mut prefs = db.preferences(id).await.unwrap();
    prefs.execution.plan_mode = true;
    prefs.new_session = false;
    assert!(db.save_preferences(id, &prefs).await.unwrap());
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let queries = Arc::new(LeavePlanDuringTurn {
        db: db.clone(),
        armed: armed.clone(),
    });
    let agent = Arc::new(ArmingAgent {
        armed,
        fail,
        workspace: Mutex::new(None),
    });
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        agent.clone(),
        temp.path().into(),
    )
    .with_workspace(queries.clone(), db.clone());
    assert_eq!(send(&service, id, "Plan it", None).await.is_err(), fail);
    // Without a read inside the service's write, the desktop's save lands just after it.
    queries.leave_plan_if_armed(id).await;
    let workspace = agent.workspace.lock().unwrap().clone().unwrap();
    (db.preferences(id).await.unwrap(), workspace)
}

#[tokio::test]
async fn recording_the_session_keeps_a_concurrent_leave_plan_save() {
    let (prefs, workspace) = turn_with_concurrent_leave_plan(false).await;
    assert!(
        !prefs.execution.plan_mode,
        "the Leave Plan save was overwritten"
    );
    assert_eq!(prefs.binding_workspace, Some(workspace));
    assert!(!prefs.new_session);
}

#[tokio::test]
async fn a_failed_turn_keeps_a_concurrent_leave_plan_save() {
    let (prefs, _) = turn_with_concurrent_leave_plan(true).await;
    assert!(
        !prefs.execution.plan_mode,
        "the Leave Plan save was overwritten"
    );
    assert!(prefs.new_session);
}
