//! Schedules made from a chat (#49): a scripted agent calls the real tool server over HTTP,
//! the approval card arrives in its turn's events, and the answer goes back through the queue.
use async_trait::async_trait;
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::LinkedChatServer;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
};
use uuid::Uuid;

struct Run {
    request: ExecutionRequest,
    events: mpsc::UnboundedSender<ExecutionEvent>,
    finish: oneshot::Sender<Result<(), String>>,
}

impl Run {
    fn chat(&self) -> Uuid {
        self.request.chat_id
    }
    fn answer(self, text: &str) {
        self.events
            .send(ExecutionEvent::TextDelta(text.into()))
            .unwrap();
        self.events
            .send(ExecutionEvent::FinalAnswerText(text.into()))
            .unwrap();
        self.finish.send(Ok(())).unwrap();
    }
}

/// Turns wait for the test. Answers to the app's own questions must never reach it.
struct Agent {
    runs: mpsc::UnboundedSender<Run>,
    leaked: mpsc::UnboundedSender<InteractionResponse>,
}

#[async_trait]
impl ExecutionAdapter for Agent {
    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        Ok(ProviderCapabilities {
            provider,
            models: vec![
                ModelCapability {
                    id: "test-model".into(),
                    label: "Test".into(),
                    efforts: vec!["low".into(), "high".into()],
                    default_effort: Some("low".into()),
                    images: true,
                    is_default: true,
                },
                ModelCapability {
                    id: "other-model".into(),
                    label: "Other".into(),
                    efforts: vec!["medium".into()],
                    default_effort: Some("medium".into()),
                    images: true,
                    is_default: false,
                },
            ],
        })
    }
    async fn execute(
        &self,
        _: ExecutionRequest,
        _: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        unreachable!()
    }
    async fn execute_controlled(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        mut responses: mpsc::UnboundedReceiver<InteractionResponse>,
        _: mpsc::UnboundedReceiver<SteerCommand>,
    ) -> Result<(), ExecutionError> {
        let leaked = self.leaked.clone();
        let watch = tokio::spawn(async move {
            while let Some(response) = responses.recv().await {
                let _ = leaked.send(response);
            }
        });
        let (finish, receiver) = oneshot::channel();
        self.runs
            .send(Run {
                request,
                events,
                finish,
            })
            .unwrap_or_else(|_| panic!("test stopped"));
        let result = receiver
            .await
            .unwrap_or(Err("dropped".into()))
            .map_err(ExecutionError::new);
        watch.abort();
        result
    }
}

struct Setup {
    queue: QueueCoordinator,
    scheduler: Arc<SchedulerService>,
    chats: ChatService,
    runs: mpsc::UnboundedReceiver<Run>,
    leaked: mpsc::UnboundedReceiver<InteractionResponse>,
    events: mpsc::UnboundedReceiver<QueueEvent>,
    _temp: tempfile::TempDir,
}

async fn setup(scheduled: bool, linked: bool) -> Setup {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    db.save_app_settings(&AppSettings {
        scheduled_tasks_enabled: scheduled,
        linked_chats_enabled: linked,
        ..Default::default()
    })
    .await
    .unwrap();
    let (runs_tx, runs) = mpsc::unbounded_channel();
    let (leaked_tx, leaked) = mpsc::unbounded_channel();
    let server = LinkedChatServer::new();
    let approvals = Arc::new(AppApprovals::default());
    let conversation = Arc::new(
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            Arc::new(Agent {
                runs: runs_tx,
                leaked: leaked_tx,
            }),
            temp.path().into(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_accepted_input_writes(db.clone())
        .with_settings(db.clone())
        .with_display(db.clone())
        .with_linked_chats(Arc::new(server.clone()))
        .with_app_approvals(approvals.clone()),
    );
    let (output, coordinator_events) = mpsc::unbounded_channel();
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
    let links = Arc::new(LinkedChatService::new(
        LinkedChatPorts {
            chats: db.clone(),
            messages: db.clone(),
            workspace: db.clone(),
            settings: db.clone(),
            display: db.clone(),
            queue_queries: db.clone(),
            store: db.clone(),
            conversation: conversation.clone(),
            queue: queue.clone(),
        },
        mpsc::unbounded_channel().0,
    ));
    server.attach(links);
    let chats = Arc::new(ChatService::new(db.clone(), db.clone()).with_setup_writes(db.clone()));
    let scheduler = Arc::new(SchedulerService::new(
        SchedulerPorts {
            store: db.clone(),
            settings: db.clone(),
            workspace: db.clone(),
            chats,
            queue: queue.clone(),
            clock: Arc::new(SystemClock),
            launch_folder: temp.path().into(),
        },
        mpsc::unbounded_channel().0,
    ));
    let (watched, events) = mpsc::unbounded_channel();
    scheduler.watch(coordinator_events, watched);
    server.attach_schedules(Arc::new(ScheduleToolService::new(ScheduleToolPorts {
        scheduler: scheduler.clone(),
        settings: db.clone(),
        workspace: db.clone(),
        chats: db.clone(),
        conversation,
        approvals,
    })));
    Setup {
        queue,
        scheduler,
        chats: ChatService::new(db.clone(), db.clone()).with_setup_writes(db.clone()),
        runs,
        leaked,
        events,
        _temp: temp,
    }
}

fn settings(mode: PermissionMode, plan_mode: bool) -> ExecutionSettings {
    ExecutionSettings {
        provider: Provider::Codex,
        model: Some("test-model".into()),
        effort: Some("high".into()),
        plan_mode,
        permissions: [(Provider::Codex, mode)].into(),
    }
}

const SCHEDULE_TOOLS: [&str; 6] = [
    "list_schedules",
    "create_schedule",
    "update_schedule",
    "set_schedule_enabled",
    "delete_schedule",
    "run_schedule_now",
];

impl Setup {
    async fn chat(&self, mode: PermissionMode, plan_mode: bool) -> Uuid {
        self.chats
            .create_chat_with_defaults(Some(settings(mode, plan_mode)))
            .await
            .unwrap()
            .id
    }

    /// Start a turn in `chat` and return it, still running, to call tools from.
    async fn turn(&mut self, chat: Uuid) -> Run {
        self.queue
            .enqueue(EnqueueInput {
                chat_id: chat,
                draft: Draft {
                    text: "Please schedule it.".into(),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
        self.next_run().await
    }

    async fn next_run(&mut self) -> Run {
        tokio::time::timeout(Duration::from_secs(5), self.runs.recv())
            .await
            .expect("a turn should start")
            .unwrap()
    }

    /// The next approval card shown in `chat`.
    async fn card(&mut self, chat: Uuid) -> Interaction {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), self.events.recv())
                .await
                .expect("a card should be shown")
                .unwrap();
            if let QueueEvent::Conversation(ConversationEvent::Interaction {
                chat_id,
                interaction,
            }) = event
                && chat_id == chat
            {
                return interaction;
            }
        }
    }

    /// Wait for the card to be taken down after it was answered.
    async fn resolved(&mut self, chat: Uuid, id: &str) {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), self.events.recv())
                .await
                .expect("the card should be resolved")
                .unwrap();
            if let QueueEvent::Conversation(ConversationEvent::InteractionResolved {
                chat_id,
                id: resolved,
            }) = event
                && chat_id == chat
                && resolved == id
            {
                return;
            }
        }
    }

    fn respond(&self, chat: Uuid, interaction: &Interaction, approved: bool) {
        self.queue.respond(RespondQueueInput {
            chat_id: chat,
            response: InteractionResponse {
                id: interaction.id.clone(),
                approved,
                answers: Default::default(),
            },
        });
    }

    async fn schedules(&self) -> Vec<Schedule> {
        self.scheduler
            .summaries()
            .await
            .unwrap()
            .into_iter()
            .map(|summary| summary.schedule)
            .collect()
    }

    /// Ask, show the card, answer it, and return the card and the tool's reply.
    async fn asked(
        &mut self,
        run: &Run,
        tool: &'static str,
        arguments: Value,
        approve: bool,
    ) -> (Interaction, String, bool) {
        let endpoint = run.request.linked_chats.clone().expect("tools offered");
        let call = tokio::spawn(async move { call(&endpoint, tool, arguments).await });
        let card = self.card(run.chat()).await;
        self.respond(run.chat(), &card, approve);
        self.resolved(run.chat(), &card.id).await;
        let (text, error) = call.await.unwrap();
        assert!(
            self.leaked.try_recv().is_err(),
            "the answer reached the provider"
        );
        (card, text, error)
    }
}

/// Call a tool as the chat whose turn this is, with the token that turn was given.
async fn call(endpoint: &LinkedChatsEndpoint, tool: &str, arguments: Value) -> (String, bool) {
    let (status, reply) = post(
        endpoint,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":arguments}}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let result = &reply["result"];
    (
        result["content"][0]["text"].as_str().unwrap().to_owned(),
        result["isError"].as_bool().unwrap(),
    )
}

async fn instructions(run: &Run) -> Option<String> {
    let endpoint = run.request.linked_chats.as_ref().unwrap();
    let (_, reply) = post(
        endpoint,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
    )
    .await;
    reply["result"]["instructions"].as_str().map(str::to_owned)
}

async fn tool_names(run: &Run) -> Vec<String> {
    let endpoint = run.request.linked_chats.as_ref().unwrap();
    let (_, reply) = post(
        endpoint,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )
    .await;
    reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

async fn post(endpoint: &LinkedChatsEndpoint, body: &Value) -> (u16, Value) {
    let address = endpoint
        .url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let body = body.to_string();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.token,
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let status = response[9..12].parse().unwrap();
    let body = response.split_once("\r\n\r\n").unwrap().1;
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn field<'a>(card: &'a Interaction, label: &str) -> &'a str {
    let InteractionKind::Approval(presentation) = &card.kind else {
        panic!("not an approval");
    };
    presentation
        .fields
        .iter()
        .find(|field| field.label == label)
        .map(|field| field.value.as_str())
        .unwrap_or_else(|| panic!("no {label} field in {presentation:?}"))
}

fn weekdays() -> Value {
    json!({
        "title": "Morning summary",
        "prompt": "Summarise yesterday's commits.",
        "repeat": { "kind": "weekdays", "time": "08:30" }
    })
}

#[tokio::test]
async fn the_tools_follow_the_scheduled_tasks_setting_alone() {
    let mut off = setup(false, false).await;
    let chat = off.chat(PermissionMode::FullAccess, false).await;
    let run = off.turn(chat).await;
    assert_eq!(run.request.linked_chats, None, "no server with both off");
    run.answer("Done.");

    let mut scheduled = setup(true, false).await;
    let chat = scheduled.chat(PermissionMode::FullAccess, false).await;
    let run = scheduled.turn(chat).await;
    assert_eq!(tool_names(&run).await, SCHEDULE_TOOLS);
    run.answer("Done.");

    let mut linked = setup(false, true).await;
    let chat = linked.chat(PermissionMode::FullAccess, false).await;
    let run = linked.turn(chat).await;
    let names = tool_names(&run).await;
    assert!(names.contains(&"start_chat".to_owned()));
    assert!(
        !names.iter().any(|name| name.contains("schedule")),
        "{names:?}"
    );
    run.answer("Done.");
}

#[tokio::test]
async fn creating_a_schedule_asks_even_in_full_access() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    let (card, text, error) = setup.asked(&run, "create_schedule", weekdays(), true).await;
    assert_eq!(card.title, "Create a schedule?");
    assert_eq!(field(&card, "Repeat"), "Weekdays at 08:30");
    assert_eq!(field(&card, "Prompt"), "Summarise yesterday's commits.");
    assert_eq!(field(&card, "Model"), "Codex, Test, high effort");
    assert_eq!(field(&card, "Permissions"), "Full access");
    assert!(!error, "{text}");
    assert!(
        text.contains("Created schedule \"Morning summary\""),
        "{text}"
    );
    let [schedule] = setup.schedules().await.try_into().unwrap();
    assert_eq!(
        schedule.cadence,
        Cadence::Weekdays {
            hour: 8,
            minute: 30
        }
    );
    assert!(schedule.enabled);
    assert!(schedule.next_due_at.is_some());
    assert_eq!(schedule.project_id, None);
    assert_eq!(
        schedule.execution,
        settings(PermissionMode::FullAccess, false)
    );
    assert_eq!(schedule.keep_runs, DEFAULT_KEEP_RUNS);
    run.answer("Done.");
}

#[tokio::test]
async fn a_declined_change_changes_nothing() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::Supervised, false).await;
    let run = setup.turn(chat).await;
    let (card, text, error) = setup
        .asked(&run, "create_schedule", weekdays(), false)
        .await;
    let InteractionKind::Approval(presentation) = &card.kind else {
        panic!("not an approval");
    };
    assert!(
        presentation
            .explanation
            .as_deref()
            .unwrap()
            .contains("waits, unseen"),
        "Supervised runs can stall"
    );
    assert!(error);
    assert!(text.contains("declined"), "{text}");
    assert!(setup.schedules().await.is_empty());
    run.answer("Done.");
}

#[tokio::test]
async fn the_agent_can_list_change_turn_off_run_and_delete() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    setup.asked(&run, "create_schedule", weekdays(), true).await;
    let id = setup.schedules().await[0].id;
    let endpoint = run.request.linked_chats.clone().unwrap();

    let (text, error) = call(&endpoint, "list_schedules", json!({})).await;
    assert!(!error, "{text}");
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed[0]["schedule_id"], id.to_string());
    assert_eq!(
        listed[0]["repeat"],
        json!({"kind":"weekdays","time":"08:30"})
    );
    assert_eq!(listed[0]["prompt"], "Summarise yesterday's commits.");

    let (card, text, error) = setup
        .asked(
            &run,
            "update_schedule",
            json!({
                "schedule_id": id,
                "repeat": { "kind": "weekly", "day": "friday", "time": "17:00" },
                "model": "other-model"
            }),
            true,
        )
        .await;
    assert!(!error, "{text}");
    assert_eq!(
        field(&card, "Repeat"),
        "Weekdays at 08:30 → Fridays at 17:00"
    );
    assert_eq!(
        field(&card, "Model"),
        "Codex, Test, high effort → Codex, Other, medium effort"
    );
    let schedule = setup.scheduler.find(id).await.unwrap().unwrap();
    assert_eq!(schedule.execution.model.as_deref(), Some("other-model"));
    assert_eq!(schedule.title, "Morning summary", "kept");

    let (_, text, error) = setup
        .asked(
            &run,
            "set_schedule_enabled",
            json!({"schedule_id": id, "enabled": false}),
            true,
        )
        .await;
    assert!(!error, "{text}");
    assert!(!setup.scheduler.find(id).await.unwrap().unwrap().enabled);

    let (_, text, error) = setup
        .asked(&run, "delete_schedule", json!({"schedule_id": id}), true)
        .await;
    assert!(!error, "{text}");
    assert!(setup.schedules().await.is_empty());
    run.answer("Done.");
}

#[tokio::test]
async fn run_now_starts_a_run_whose_chat_may_only_look() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    setup.asked(&run, "create_schedule", weekdays(), true).await;
    let id = setup.schedules().await[0].id;
    let (_, text, error) = setup
        .asked(&run, "run_schedule_now", json!({"schedule_id": id}), true)
        .await;
    assert!(!error, "{text}");
    assert_eq!(instructions(&run).await, None, "linked chats are off");
    run.answer("Done.");
    let scheduled = setup.next_run().await;
    assert_eq!(scheduled.request.prompt, "Summarise yesterday's commits.");
    assert_eq!(tool_names(&scheduled).await, ["list_schedules"]);
    // Schedules need no instructions, and a scheduled run starts no chats.
    assert_eq!(instructions(&scheduled).await, None);
    let endpoint = scheduled.request.linked_chats.clone().unwrap();
    let (text, error) = call(&endpoint, "delete_schedule", json!({"schedule_id": id})).await;
    assert!(error);
    assert!(text.contains("started by a schedule"), "{text}");
    assert_eq!(setup.schedules().await.len(), 1);
    scheduled.answer("Done.");
}

#[tokio::test]
async fn bad_requests_and_plan_mode_are_refused_without_a_card() {
    let mut setup = setup(true, false).await;
    let planning = setup.chat(PermissionMode::FullAccess, true).await;
    let run = setup.turn(planning).await;
    let endpoint = run.request.linked_chats.clone().unwrap();
    let (text, error) = call(&endpoint, "create_schedule", weekdays()).await;
    assert!(error);
    assert!(text.contains("Plan mode"), "{text}");
    run.answer("Done.");

    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    let endpoint = run.request.linked_chats.clone().unwrap();
    for (arguments, expected) in [
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"daily","time":"25:00"}}),
            "between 00:00 and 23:59",
        ),
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"hourly"}}),
            "Unknown repeat kind",
        ),
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"weekly","time":"09:00"}}),
            "day is required",
        ),
        (
            json!({"title":"T","prompt":"  ","repeat":{"kind":"daily","time":"09:00"}}),
            "Write the prompt",
        ),
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"daily","time":"09:00"},"model":"nope"}),
            "not available",
        ),
    ] {
        let (text, error) = call(&endpoint, "create_schedule", arguments).await;
        assert!(error, "{text}");
        assert!(text.contains(expected), "{text}");
    }
    let (text, error) = call(
        &endpoint,
        "delete_schedule",
        json!({"schedule_id": Uuid::new_v4()}),
    )
    .await;
    assert!(error);
    assert!(text.contains("list_schedules"), "{text}");
    assert!(setup.schedules().await.is_empty());
    assert!(
        setup.events.try_recv().into_iter().all(|event| !matches!(
            event,
            QueueEvent::Conversation(ConversationEvent::Interaction { .. })
        )),
        "no card for a refused call"
    );
    run.answer("Done.");
}

#[tokio::test]
async fn a_scheduled_run_is_not_told_about_start_chat_even_with_linked_chats_on() {
    let mut setup = setup(true, true).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    assert!(
        instructions(&run)
            .await
            .is_some_and(|t| t.contains("start_chat"))
    );
    setup.asked(&run, "create_schedule", weekdays(), true).await;
    let id = setup.schedules().await[0].id;
    setup
        .asked(&run, "run_schedule_now", json!({"schedule_id": id}), true)
        .await;
    run.answer("Done.");
    let scheduled = setup.next_run().await;
    assert_eq!(instructions(&scheduled).await, None);
    scheduled.answer("Done.");
}
