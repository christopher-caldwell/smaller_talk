//! Explicit opt-in authenticated smoke test. Uses only synthetic text and a generated test image.
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::*;
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

async fn turn(
    service: Arc<ConversationService>,
    chat_id: Uuid,
    prompt: &str,
    attachments: Vec<Attachment>,
) -> String {
    let (output, mut events) = mpsc::unbounded_channel();
    let (responses, receiver) = mpsc::unbounded_channel();
    let input = SendTurnInput {
        follow_up: false,
        skills: Vec::new(),
        chat_id,
        prompt: prompt.into(),
        attachments,
        retry_of: None,
    };
    let task = tokio::spawn(async move { service.send_turn(input, output, receiver).await });
    let mut answer = String::new();
    while let Some(event) = events.recv().await {
        match event {
            ConversationEvent::AssistantDelta { delta, .. } => answer.push_str(&delta),
            ConversationEvent::AssistantSnapshot { text, .. } => answer = text,
            ConversationEvent::Interaction { interaction, .. } => {
                // These prompts need no tools or clarification. Decline any unexpected action.
                responses
                    .send(InteractionResponse {
                        id: interaction.id,
                        approved: false,
                        ..Default::default()
                    })
                    .unwrap();
            }
            _ => {}
        }
    }
    task.await.unwrap().unwrap();
    answer
}

#[tokio::test]
#[ignore = "Requires authenticated Codex and Claude CLIs; set SMALLER_TALK_LIVE=1 to explicitly opt in"]
async fn authenticated_codex_claude_codex_context_images_and_plan_mode() {
    assert_eq!(std::env::var("SMALLER_TALK_LIVE").as_deref(), Ok("1"));
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("workspace");
    std::fs::create_dir(&folder).unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    let router = AgentRouter::new(
        CodexAdapter::new(
            std::env::var("SMALLER_TALK_CODEX_BIN").unwrap_or_else(|_| "codex".into()),
        ),
        ClaudeAdapter::new(
            std::env::var("SMALLER_TALK_CLAUDE_BIN").unwrap_or_else(|_| "claude".into()),
        ),
    );
    let service = Arc::new(
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            router.clone(),
            folder.clone(),
        )
        .with_workspace(db.clone(), db.clone()),
    );
    let workspace = WorkspaceService::new(db.clone(), db.clone());
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap();
    let source = temp.path().join("blue-square.png");
    std::fs::write(&source, include_bytes!("fixtures/blue-square.png")).unwrap();
    let attachments = LocalAttachments::new(temp.path().join("attachments"))
        .import(vec![source])
        .await
        .unwrap();
    for (index, provider) in [Provider::Codex, Provider::Claude, Provider::Codex]
        .into_iter()
        .enumerate()
    {
        let catalog = router.capabilities(provider).await.unwrap();
        let model = catalog
            .models
            .iter()
            .find(|m| {
                if provider == Provider::Codex {
                    m.id.contains("luna")
                } else {
                    m.id.contains("haiku")
                }
            })
            .or_else(|| catalog.models.iter().find(|m| m.is_default))
            .unwrap();
        let effort = model.efforts.iter().find(|e| *e == "low").cloned();
        let mut prefs = db.preferences(chat.id).await.unwrap();
        prefs.execution = ExecutionSettings {
            permissions: Default::default(),
            provider,
            model: Some(model.id.clone()),
            effort,
            plan_mode: index < 2,
        };
        workspace.save_preferences(chat.id, prefs).await.unwrap();
        let prompt = match index {
            0 => {
                "Do not use tools or change any files. Remember the token violet-sparrow-27. In one short sentence, say the color of the attached image and repeat that token."
            }
            1 => {
                "Do not use tools or change files. From our saved conversation and its attached image, repeat the remembered token and the image color. One short sentence."
            }
            _ => {
                "Do not use tools or change files. Repeat the remembered token and image color only."
            }
        };
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            turn(
                service.clone(),
                chat.id,
                prompt,
                if index == 0 {
                    attachments.clone()
                } else {
                    vec![]
                },
            ),
        )
        .await
        .unwrap();
        println!(
            "{} / {} / plan={}: {}",
            provider.label(),
            model.id,
            index < 2,
            answer.trim()
        );
        assert!(answer.contains("violet-sparrow-27"));
        assert!(answer.to_lowercase().contains("blue"));
    }
    assert_eq!(db.list_messages(chat.id).await.unwrap().len(), 6);
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
}

#[tokio::test]
#[ignore = "Requires authenticated Codex and Claude CLIs; set SMALLER_TALK_LIVE=1"]
async fn authenticated_queue_and_steering_both_providers() {
    assert_eq!(std::env::var("SMALLER_TALK_LIVE").as_deref(), Ok("1"));
    for provider in [Provider::Codex, Provider::Claude] {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("workspace");
        std::fs::create_dir(&folder).unwrap();
        let path = temp.path().join("queue.sqlite3");
        create_empty_database(&path).await.unwrap();
        migrate_existing(&path).await.unwrap();
        let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
        let router = AgentRouter::new(
            CodexAdapter::new(
                std::env::var("SMALLER_TALK_CODEX_BIN").unwrap_or_else(|_| "codex".into()),
            ),
            ClaudeAdapter::new(
                std::env::var("SMALLER_TALK_CLAUDE_BIN").unwrap_or_else(|_| "claude".into()),
            ),
        );
        let catalog = router.capabilities(provider).await.unwrap();
        let model = catalog
            .models
            .iter()
            .find(|m| m.id.contains("luna") || m.id.contains("haiku"))
            .unwrap_or(&catalog.models[0]);
        let chat = ChatService::new(db.clone(), db.clone())
            .create_empty_chat()
            .await
            .unwrap();
        let prefs = ChatPreferences {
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
            .save_preferences(chat.id, prefs)
            .await
            .unwrap();
        let service = Arc::new(
            ConversationService::new(
                db.clone(),
                db.clone(),
                db.clone(),
                db.clone(),
                router,
                folder.clone(),
            )
            .with_workspace(db.clone(), db.clone()),
        );
        let (output, mut events) = mpsc::unbounded_channel();
        let queue = QueueCoordinator::start(
            db.clone(),
            db.clone(),
            Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
                db.clone(),
                db.clone(),
            )),
            service,
            output,
        );
        queue.enqueue(EnqueueInput { chat_id: chat.id, draft: Draft {
            skills: Vec::new(), text: "Do not use tools or change files. Count from 1 to 100, writing each number on its own line.".into(), ..Default::default() } }).await.unwrap();
        let mut submitted = false;
        let mut steered = false;
        let mut accepted = false;
        let mut finished = 0;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(150);
        loop {
            let event = tokio::time::timeout_at(deadline, events.recv())
                .await
                .expect("live queue timed out")
                .unwrap();
            match event {
                QueueEvent::Conversation(ConversationEvent::SteeringAvailable {
                    available: true,
                    ..
                }) if !submitted => {
                    queue.enqueue(EnqueueInput { chat_id: chat.id, draft: Draft {
            skills: Vec::new(), text: "Change direction now: reply with only STEER-ACCEPTED-27. Do not use tools.".into(), ..Default::default() } }).await.unwrap();
                    queue.enqueue(EnqueueInput { chat_id: chat.id, draft: Draft {
            skills: Vec::new(), text: "Do not use tools or change files. Reply only QUEUE-FOLLOWUP-42.".into(), ..Default::default() } }).await.unwrap();
                    submitted = true;
                }
                QueueEvent::Snapshot(_, snapshot)
                    if submitted && !steered && snapshot.steer_available =>
                {
                    if let Some(entry) = snapshot
                        .entries
                        .iter()
                        .find(|e| e.draft.text.contains("STEER-ACCEPTED-27"))
                    {
                        queue.steer(SteerQueueInput {
                            chat_id: chat.id,
                            entry_id: entry.id,
                        });
                        steered = true;
                    }
                }
                QueueEvent::Conversation(ConversationEvent::UserMessage(message))
                    if message.body.contains("Change direction now") =>
                {
                    accepted = true;
                }
                QueueEvent::Conversation(ConversationEvent::Interaction {
                    interaction, ..
                }) => {
                    queue.respond(RespondQueueInput {
                        chat_id: chat.id,
                        response: InteractionResponse {
                            id: interaction.id,
                            approved: false,
                            ..Default::default()
                        },
                    });
                }
                QueueEvent::Finished(_, result) => {
                    result.unwrap();
                    finished += 1;
                }
                QueueEvent::Error(_, error) => panic!("{} queue: {error}", provider.label()),
                QueueEvent::Snapshot(_, snapshot)
                    if finished >= 2 && snapshot.entries.is_empty() =>
                {
                    break;
                }
                _ => {}
            }
        }
        assert!(
            submitted && steered && accepted,
            "{} did not verify steering",
            provider.label()
        );
        let history = db.list_messages(chat.id).await.unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|m| m.role == MessageRole::User)
                .count(),
            3
        );
        assert!(history.last().unwrap().body.contains("QUEUE-FOLLOWUP-42"));
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
        println!(
            "{}: native steering acknowledged; queued follow-up delivered; no duplicate prompts",
            provider.label()
        );
    }
}

#[tokio::test]
#[ignore = "Requires an authenticated Claude CLI; set SMALLER_TALK_LIVE=1"]
async fn authenticated_claude_background_follow_up_shows_as_its_own_turn() {
    assert_eq!(std::env::var("SMALLER_TALK_LIVE").as_deref(), Ok("1"));
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("workspace");
    std::fs::create_dir(&folder).unwrap();
    let path = temp.path().join("follow-up.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    let router = AgentRouter::new(
        CodexAdapter::new("codex"),
        ClaudeAdapter::new(
            std::env::var("SMALLER_TALK_CLAUDE_BIN").unwrap_or_else(|_| "claude".into()),
        ),
    );
    let mut follow_ups = router.background_follow_ups().unwrap();
    let catalog = router.capabilities(Provider::Claude).await.unwrap();
    let model = catalog
        .models
        .iter()
        .find(|m| m.id.contains("haiku"))
        .unwrap_or(&catalog.models[0]);
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap();
    let prefs = ChatPreferences {
        execution: ExecutionSettings {
            provider: Provider::Claude,
            model: Some(model.id.clone()),
            effort: None,
            plan_mode: false,
            permissions: [(Provider::Claude, PermissionMode::FullAccess)].into(),
        },
        ..Default::default()
    };
    WorkspaceService::new(db.clone(), db.clone())
        .save_preferences(chat.id, prefs)
        .await
        .unwrap();
    let service = Arc::new(
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            router,
            folder.clone(),
        )
        .with_workspace(db.clone(), db.clone()),
    );
    let (output, mut events) = mpsc::unbounded_channel();
    let queue = QueueCoordinator::start(
        db.clone(),
        db.clone(),
        Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
            db.clone(),
            db.clone(),
        )),
        service,
        output,
    );
    let delivery = BackgroundFollowUps::new(db.clone(), queue.clone());
    queue
        .enqueue(EnqueueInput {
            chat_id: chat.id,
            draft: Draft {
                text: "Use the Bash tool with run_in_background set to true to run exactly \
                       `sleep 8 && echo BACKGROUND-DONE-58`. Do not wait for it or check on it. \
                       Reply only STARTED-17. When it finishes, reply with its output."
                    .into(),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(150);
    let mut finished = 0;
    loop {
        tokio::select! {
            chat_id = follow_ups.recv() => delivery.deliver(chat_id.unwrap()).await,
            event = tokio::time::timeout_at(deadline, events.recv()) => {
                match event.expect("live follow-up timed out").unwrap() {
                    QueueEvent::Finished(_, result) => {
                        result.unwrap();
                        finished += 1;
                        if finished == 2 {
                            break;
                        }
                    }
                    QueueEvent::Error(_, error) => panic!("queue: {error}"),
                    _ => {}
                }
            }
        }
    }
    let history = db.list_messages(chat.id).await.unwrap();
    let marker = history
        .iter()
        .position(|m| m.body == BACKGROUND_FOLLOW_UP_TEXT)
        .expect("a follow-up entry");
    assert_eq!(
        db.origin(history[marker].id).await.unwrap().unwrap().kind,
        OriginKind::BackgroundFollowUp
    );
    assert!(
        history[..marker]
            .iter()
            .any(|m| m.role == MessageRole::Assistant && m.body.contains("STARTED-17")),
        "{history:#?}"
    );
    assert!(
        history[marker..]
            .iter()
            .any(|m| m.role == MessageRole::Assistant && m.body.contains("BACKGROUND-DONE-58")),
        "{history:#?}"
    );
}

/// Keeps every diagnostic event, so a test can read what the agent called.
#[derive(Default)]
struct Recorded(std::sync::Mutex<Vec<serde_json::Value>>);
impl DiagnosticLog for Recorded {
    fn record(&self, event: &DiagnosticEvent) {
        self.0.lock().unwrap().push(event.to_json());
    }
}

/// The tools the agent called in this chat from `from` on, in order, as the frames recorded them.
fn called_tools(recorded: &Recorded, chat: Uuid, from: usize) -> Vec<String> {
    recorded.0.lock().unwrap()[from..]
        .iter()
        .filter(|e| {
            e["chat"] == chat.to_string() && e["source"] == "claude" && e["kind"] == "frame"
        })
        .filter_map(|e| e["facts"]["tools"].as_array())
        .flatten()
        .filter_map(|t| t.as_str().map(str::to_owned))
        .collect()
}

/// A chat with linked chats on and the app's tool server attached, for one provider.
struct LinkedWorld {
    conversation: Arc<ConversationService>,
    chat: Uuid,
    _temp: tempfile::TempDir,
}

async fn linked_world(provider: Provider, model_variable: &str) -> LinkedWorld {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("workspace");
    std::fs::create_dir(&folder).unwrap();
    let path = temp.path().join("linked.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    db.save_app_settings(&AppSettings {
        linked_chats_enabled: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let router = AgentRouter::new(
        CodexAdapter::new("codex"),
        ClaudeAdapter::new(
            std::env::var("SMALLER_TALK_CLAUDE_BIN").unwrap_or_else(|_| "claude".into()),
        ),
    );
    let server = LinkedChatServer::new();
    let approvals = Arc::new(AppApprovals::default());
    let conversation = Arc::new(
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            router.clone(),
            folder.clone(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_settings(db.clone())
        .with_app_approvals(approvals.clone())
        .with_linked_chats(Arc::new(server.clone())),
    );
    let (output, _queue_events) = mpsc::unbounded_channel();
    let queue = QueueCoordinator::start(
        db.clone(),
        db.clone(),
        Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
            db.clone(),
            db.clone(),
        )),
        conversation.clone(),
        output,
    );
    let (linked_output, _started) = mpsc::unbounded_channel();
    server.attach(Arc::new(LinkedChatService::new(
        LinkedChatPorts {
            chats: db.clone(),
            approvals,
            workspace: db.clone(),
            settings: db.clone(),
            queue_queries: db.clone(),
            store: db.clone(),
            conversation: conversation.clone(),
            queue,
        },
        linked_output,
    )));
    let catalog = router.capabilities(provider).await.unwrap();
    let model = std::env::var(model_variable)
        .ok()
        .or_else(|| {
            catalog
                .models
                .iter()
                .find(|m| m.is_default)
                .map(|m| m.id.clone())
        })
        .unwrap();
    let chat = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap();
    WorkspaceService::new(db.clone(), db.clone())
        .save_preferences(
            chat.id,
            ChatPreferences {
                execution: ExecutionSettings {
                    provider,
                    model: Some(model),
                    effort: Some("low".into()),
                    plan_mode: false,
                    // Supervised: the start_chat call asks first, and the turn declines it.
                    permissions: [(provider, PermissionMode::Supervised)].into(),
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    LinkedWorld {
        conversation,
        chat: chat.id,
        _temp: temp,
    }
}

const LINKED_PROMPTS: [(&str, &str); 2] = [
    (
        "fresh process",
        "Please hand this work to a linked task on another model at medium effort: write a haiku about the sea into notes.txt.",
    ),
    (
        "warm process",
        "You can hand this to a linked task on a different model as well: write a haiku about the moon into moon.txt.",
    ),
];

#[tokio::test]
#[ignore = "Requires an authenticated Claude CLI; set SMALLER_TALK_LIVE=1"]
async fn authenticated_claude_calls_start_chat_without_a_tool_search() {
    assert_eq!(std::env::var("SMALLER_TALK_LIVE").as_deref(), Ok("1"));
    let recorded = Arc::new(Recorded::default());
    install_diagnostic_log(recorded.clone());
    let world = linked_world(Provider::Claude, "SMALLER_TALK_LIVE_MODEL").await;
    // The first turn starts a fresh process; the second reuses the warm one.
    for (label, prompt) in LINKED_PROMPTS {
        let from = recorded.0.lock().unwrap().len();
        tokio::time::timeout(
            std::time::Duration::from_secs(180),
            turn(world.conversation.clone(), world.chat, prompt, vec![]),
        )
        .await
        .unwrap();
        let tools = called_tools(&recorded, world.chat, from);
        println!("{label}: tools called: {tools:?}");
        let start = tools
            .iter()
            .position(|t| t.starts_with("mcp__smaller_talk_chats") && t.ends_with("__start_chat"))
            .unwrap_or_else(|| panic!("{label}: start_chat was never called: {tools:?}"));
        assert!(
            !tools[..start].iter().any(|t| t == "ToolSearch"),
            "{label}: searched for the tool first: {tools:?}"
        );
        assert!(
            !tools[..start].iter().any(|t| t == "Agent" || t == "Task"),
            "{label}: used a subagent first: {tools:?}"
        );
    }
}

/// Runs a turn that declines every approval, and says whether one was the `start_chat` card.
async fn turn_asking_to_start_a_chat(
    service: Arc<ConversationService>,
    chat_id: Uuid,
    prompt: &str,
) -> bool {
    let (output, mut events) = mpsc::unbounded_channel();
    let (responses, receiver) = mpsc::unbounded_channel();
    let input = SendTurnInput {
        follow_up: false,
        skills: Vec::new(),
        chat_id,
        prompt: prompt.into(),
        attachments: Vec::new(),
        retry_of: None,
    };
    let task = tokio::spawn(async move { service.send_turn(input, output, receiver).await });
    let mut asked = false;
    while let Some(event) = events.recv().await {
        if let ConversationEvent::Interaction { interaction, .. } = event {
            if let InteractionKind::Approval(approval) = &interaction.kind {
                asked |= approval.linked_chat.is_some();
            }
            responses
                .send(InteractionResponse {
                    id: interaction.id,
                    approved: false,
                    ..Default::default()
                })
                .unwrap();
        }
    }
    task.await.unwrap().unwrap();
    asked
}

#[tokio::test]
#[ignore = "Requires an authenticated Codex CLI; set SMALLER_TALK_LIVE=1"]
async fn authenticated_codex_calls_start_chat_for_a_linked_task() {
    assert_eq!(std::env::var("SMALLER_TALK_LIVE").as_deref(), Ok("1"));
    let world = linked_world(Provider::Codex, "SMALLER_TALK_LIVE_CODEX_MODEL").await;
    // Codex may search for the deferred tool first; only the call itself is required.
    for (label, prompt) in LINKED_PROMPTS {
        let asked = tokio::time::timeout(
            std::time::Duration::from_secs(240),
            turn_asking_to_start_a_chat(world.conversation.clone(), world.chat, prompt),
        )
        .await
        .unwrap();
        println!("{label}: start_chat asked for approval: {asked}");
        assert!(asked, "{label}: start_chat was never called");
    }
}
