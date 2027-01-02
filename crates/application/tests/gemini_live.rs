//! Explicitly opted-in Antigravity verification against disposable SQLite and project files.
mod sqlite;

use smaller_talk_application::*;
use smaller_talk_database::{SqliteChatStore, SqliteUnitOfWork, open_existing};
use smaller_talk_domain::*;
use smaller_talk_infrastructure::{AgentRouter, LinkedChatServer, LocalAttachments};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

const MODEL: &str = "gemini-helium";
const LIMIT: Duration = Duration::from_secs(55);

struct World {
    temp: tempfile::TempDir,
    workspace: PathBuf,
    database: PathBuf,
    db: Arc<SqliteChatStore>,
    router: Arc<AgentRouter>,
    settings: ExecutionSettings,
}

impl World {
    async fn new() -> Self {
        let router = live_router();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("project");
        std::fs::create_dir(&workspace).unwrap();
        let database = root.join("chats.sqlite3");
        let db = sqlite::store(&database).await;
        let caps = router.refresh(Provider::Gemini).await.unwrap();
        let helium = caps
            .models
            .iter()
            .find(|model| model.id == MODEL)
            .expect("the signed-in account must offer Gemini Helium");
        let effort = helium
            .efforts
            .iter()
            .find(|effort| effort.eq_ignore_ascii_case("low"))
            .expect("Helium must advertise low thinking for this test")
            .clone();
        db.save_app_settings(&app_settings()).await.unwrap();
        Self {
            temp,
            workspace,
            database,
            db,
            router,
            settings: ExecutionSettings {
                provider: Provider::Gemini,
                model: Some(MODEL.into()),
                effort: Some(effort),
                ..Default::default()
            },
        }
    }

    fn conversation(&self, db: Arc<SqliteChatStore>) -> ConversationService {
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            self.router.clone(),
            self.workspace.clone(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_accepted_input_writes(db.clone())
        .with_settings(db.clone())
        .with_instructions(
            Arc::new(InstructionService::new(db.clone(), db.clone(), db.clone())),
            db.clone(),
        )
        .with_skills(Arc::new(SkillService::new(self.router.clone())), db.clone())
        .with_display(db.clone())
        .with_plans(db.clone())
        .with_delegations(db)
    }

    async fn chat(&self, plan_mode: bool) -> Uuid {
        let chat = ChatService::new(self.db.clone(), self.db.clone())
            .create_empty_chat()
            .await
            .unwrap()
            .id;
        self.db
            .save_preferences(
                chat,
                &ChatPreferences {
                    execution: ExecutionSettings {
                        plan_mode,
                        ..self.settings.clone()
                    },
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        chat
    }
}

fn live_router() -> Arc<AgentRouter> {
    assert_eq!(
        std::env::var("SMALLER_TALK_LIVE_GEMINI").as_deref(),
        Ok("1")
    );
    let executable = std::env::var_os("SMALLER_TALK_GEMINI_BIN")
        .expect("point at an authenticated Antigravity CLI");
    AgentRouter::configured(|provider| {
        if provider == Provider::Gemini {
            (PathBuf::from(&executable), true)
        } else {
            (PathBuf::from("fixture-missing"), false)
        }
    })
}

fn app_settings() -> AppSettings {
    let mut settings = AppSettings::default();
    settings.provider_mut(Provider::Gemini).enabled = true;
    settings
}

fn instructions(text: &str) -> AppSettings {
    AppSettings {
        instructions: CustomInstructions {
            enabled: true,
            text: text.into(),
        },
        ..app_settings()
    }
}

fn input(chat: Uuid, prompt: impl Into<String>) -> SendTurnInput {
    SendTurnInput {
        chat_id: chat,
        prompt: prompt.into(),
        follow_up: false,
        skills: vec![],
        attachments: vec![],
        retry_of: None,
    }
}

fn require_review(workspace: &std::path::Path) {
    // Scope the review policy to the scratch project. The real account may auto-approve edits.
    let hooks = workspace.join(".agents");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(
        hooks.join("hooks.json"),
        serde_json::json!({
            "parity-approval": {"PreToolUse": [{"matcher": ".*", "hooks": [
                {"type": "command", "command": "/usr/bin/python3 ./approval_hook.py"}
            ]}]}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        hooks.join("approval_hook.py"),
        r#"
import json, sys
args = json.dumps(json.load(sys.stdin).get('toolCall', {}).get('args', {}))
print(json.dumps({'decision': 'force_ask'} if
                 any(name in args for name in ('approval-yes.txt', 'approval-no.txt', 'stop-probe.txt', 'shell-allow.txt')) else {}))
"#,
    )
    .unwrap();
}

#[derive(Default)]
struct Transcript {
    reply: String,
    approvals: usize,
    questions: usize,
}

async fn turn(
    service: Arc<ConversationService>,
    input: SendTurnInput,
    approve: impl Fn(&ApprovalPresentation) -> bool,
) -> Transcript {
    let (transcript, result) = turn_result(service, input, approve).await;
    result.unwrap();
    transcript
}

async fn turn_result(
    service: Arc<ConversationService>,
    input: SendTurnInput,
    approve: impl Fn(&ApprovalPresentation) -> bool,
) -> (Transcript, Result<(), SendMessageError>) {
    turn_interactive(service, input, |kind| InteractionResponse {
        approved: matches!(kind, InteractionKind::Approval(card) if approve(card)),
        ..Default::default()
    })
    .await
}

async fn turn_interactive(
    service: Arc<ConversationService>,
    input: SendTurnInput,
    respond: impl Fn(&InteractionKind) -> InteractionResponse,
) -> (Transcript, Result<(), SendMessageError>) {
    let (output, mut events) = mpsc::unbounded_channel();
    let (responses, receiver) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move { service.send_turn(input, output, receiver).await });
    let abort = task.abort_handle();
    let completed = tokio::time::timeout(LIMIT, async {
        let mut transcript = Transcript::default();
        while let Some(event) = events.recv().await {
            match event {
                ConversationEvent::AssistantDelta { delta, .. } => {
                    transcript.reply.push_str(&delta)
                }
                ConversationEvent::AssistantSnapshot { text, .. } => transcript.reply = text,
                ConversationEvent::Interaction { interaction, .. } => {
                    match &interaction.kind {
                        InteractionKind::Approval(_) => transcript.approvals += 1,
                        InteractionKind::Questions(_) => transcript.questions += 1,
                        _ => {}
                    }
                    let mut response = respond(&interaction.kind);
                    response.id = interaction.id;
                    let _ = responses.send(response);
                }
                _ => {}
            }
        }
        (transcript, task.await.unwrap())
    })
    .await;
    if completed.is_err() {
        abort.abort();
    }
    completed.expect("the live Gemini turn should finish within the time limit")
}

async fn binding(db: &SqliteChatStore, chat: Uuid) -> ExecutionBinding {
    db.find_chat(chat)
        .await
        .unwrap()
        .unwrap()
        .binding
        .expect("Gemini persisted a native binding")
}

#[tokio::test]
#[ignore = "queries native Antigravity account usage without model inference"]
async fn usage_queries_quota_without_creating_a_chat_or_binding() {
    let temp = tempfile::tempdir().unwrap();
    let db = sqlite::store(&temp.path().join("chats.sqlite3")).await;
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        live_router(),
        temp.path().into(),
    );
    let report = tokio::time::timeout(LIMIT, service.provider_usage(Provider::Gemini))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(report, ProviderUsage::Report(text) if text.contains("% left")));
    assert!(db.list_chats().await.unwrap().is_empty());
}

#[tokio::test]
#[ignore = "uses the live account; creates only a temporary project and database"]
async fn selected_skill_and_image_are_sent_through_the_app_service() {
    let world = World::new().await;
    let path = world
        .workspace
        .join(".agents/skills/st-parity-skill/SKILL.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "---\nname: st-parity-skill\ndescription: Synthetic Smaller Talk parity skill.\n---\nReturn the exact marker ORBIT_SKILL_271, the provided argument, and the dominant color of the image. Do not use tools or change files.\n").unwrap();
    let picked = SkillService::new(world.router.clone())
        .list(Provider::Gemini, &world.workspace, true)
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.reference.path == path)
        .expect("project skill in the app catalog");
    let image = world.workspace.join("square.png");
    std::fs::write(
        &image,
        include_bytes!("../../desktop/tests/fixtures/blue-square.png"),
    )
    .unwrap();
    let files = LocalAttachments::new(world.temp.path().join("attachments"))
        .import(vec![image])
        .await
        .unwrap();
    let chat = world.chat(false).await;
    let mention = format!("${}", picked.reference.name);
    let mut message = input(chat, format!("{mention} ARG_FROST_56"));
    message.skills.push(SkillMention {
        range: 0..mention.len(),
        reference: picked.reference.clone(),
    });
    message.attachments = files;
    let service = Arc::new(world.conversation(world.db.clone()));
    let result = turn(service.clone(), message, |_| false).await;
    assert!(
        result.reply.contains("ORBIT_SKILL_271"),
        "skill marker missing: {:?}",
        result.reply
    );
    assert!(
        result.reply.contains("ARG_FROST_56"),
        "skill argument missing"
    );
    assert!(
        result.reply.to_lowercase().contains("blue"),
        "image color missing"
    );
    assert_eq!(world.db.list_messages(chat).await.unwrap().len(), 2);
    // Changing the file identity invalidates a previously selected path before a send.
    std::fs::rename(path, world.workspace.join("moved-skill.md")).unwrap();
    let selected = [SkillMention {
        range: 0..mention.len(),
        reference: picked.reference,
    }];
    assert!(
        service
            .validate_skills(Provider::Gemini, &world.workspace, &mention, &selected)
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "uses live Helium and its compactor with a disposable database"]
async fn compact_and_reopen_keep_context_and_instruction_edits_replace_the_session() {
    let world = World::new().await;
    let chat = world.chat(false).await;
    world
        .db
        .save_app_settings(&instructions("End each final answer with MARK_ALPHA_57."))
        .await
        .unwrap();
    let service = Arc::new(world.conversation(world.db.clone()));
    let notes = "In the synthetic workshop: a teal desk, amber chair, and copper lamp. ".repeat(20);
    let first = turn(service.clone(), input(chat, format!(
        "Do not use tools. Remember the token CRANE_COPPER_284 for later. {notes} Acknowledge in one short line."
    )), |_| false).await;
    assert!(first.reply.contains("MARK_ALPHA_57"));
    let before = world.db.list_messages(chat).await.unwrap();
    let original = binding(&world.db, chat).await;
    assert!(matches!(
        composer_command("/compact"),
        ComposerCommand::Compact
    ));
    assert!(matches!(
        composer_command("/compact extra"),
        ComposerCommand::Invalid(_)
    ));
    assert_eq!(composer_command("/usage"), ComposerCommand::Usage);
    let compacted = tokio::time::timeout(LIMIT, service.compact_conversation(chat)).await;
    assert_eq!(world.db.list_messages(chat).await.unwrap(), before);
    assert_eq!(binding(&world.db, chat).await, original);
    drop(service);

    let reopened = Arc::new(SqliteChatStore::new(
        open_existing(&world.database).await.unwrap(),
    ));
    let service = Arc::new(world.conversation(reopened.clone()));
    let recall = turn(
        service.clone(),
        input(
            chat,
            "Do not use tools. Repeat the exact token I asked you to remember, in one line.",
        ),
        |_| false,
    )
    .await;
    assert!(
        recall.reply.contains("CRANE_COPPER_284"),
        "reopened session lost the prior context"
    );
    assert!(
        recall.reply.contains("MARK_ALPHA_57"),
        "reopened session lost custom instructions"
    );
    assert_eq!(binding(&reopened, chat).await, original);
    reopened
        .save_app_settings(&instructions("End each final answer with MARK_BETA_63."))
        .await
        .unwrap();
    let edited = turn(
        service.clone(),
        input(chat, "No tools. Give a one-word greeting."),
        |_| false,
    )
    .await;
    assert!(edited.reply.contains("MARK_BETA_63") && !edited.reply.contains("MARK_ALPHA_57"));
    let changed = binding(&reopened, chat).await;
    assert_ne!(changed.native_session_id, original.native_session_id);
    reopened.save_app_settings(&app_settings()).await.unwrap();
    let cleared = turn(
        service,
        input(chat, "No tools. Reply exactly with CLEAR_84."),
        |_| false,
    )
    .await;
    assert_eq!(cleared.reply.trim(), "CLEAR_84");
    assert_ne!(
        binding(&reopened, chat).await.native_session_id,
        changed.native_session_id
    );
    eprintln!(
        "Reopened SQLite restored Gemini context; edited and cleared instructions replaced native bindings."
    );
    assert_eq!(
        compacted
            .expect("compaction exceeded the verification timeout")
            .unwrap(),
        CompactionOutcome::Compacted
    );
}

#[tokio::test]
#[ignore = "checks native approvals and Plan mode against disposable files"]
async fn plan_mode_keeps_proposed_changes_out_of_the_workspace() {
    let world = World::new().await;
    let service = Arc::new(world.conversation(world.db.clone()));
    let plan = world.chat(true).await;
    let proposed = turn(service.clone(), input(plan,
        "Plan the creation of plan-only.txt containing TEST_PLAN. Stay in Plan mode; report the plan without running commands or writing the file."
    ), |_| false).await;
    assert!(!proposed.reply.trim().is_empty());
    assert!(!world.workspace.join("plan-only.txt").exists());
}

#[tokio::test]
#[ignore = "checks native one-time approvals against disposable files"]
async fn one_time_approvals_respect_disposable_file_boundaries() {
    let world = World::new().await;
    let service = Arc::new(world.conversation(world.db.clone()));
    require_review(&world.workspace);
    let chat = world.chat(false).await;
    let approved = turn(service.clone(), input(chat,
        "Use the native file editing tool, not a shell command, to create approval-yes.txt containing ONLY ALLOW_72. After the attempt, always give a one-line user-visible response saying whether the file was created."
    ), |card| card.raw_arguments.contains("approval-yes.txt") || card.fields.iter().any(|field| field.value.contains("approval-yes.txt"))).await;
    eprintln!(
        "Allowed-edit attempt received {} approval card(s).",
        approved.approvals
    );
    let (denied, denial_result) = turn_result(service, input(chat,
        "Use the native file editing tool, not a shell command, to create approval-no.txt containing ONLY DENY_59. If denied, do not retry with another tool. Always finish with a user-visible sentence saying whether the edit was allowed."
    ), |_| false).await;
    eprintln!(
        "Denied-edit attempt received {} approval card(s).",
        denied.approvals
    );
    assert!(
        approved.approvals > 0 && denied.approvals > 0,
        "the CLI did not surface both forced requests (allow {}, deny {})",
        approved.approvals,
        denied.approvals
    );
    assert_eq!(
        std::fs::read_to_string(world.workspace.join("approval-yes.txt"))
            .unwrap()
            .trim(),
        "ALLOW_72"
    );
    assert!(!world.workspace.join("approval-no.txt").exists());
    denial_result.expect("a denied edit should complete without an empty-response error");
}

#[tokio::test]
#[ignore = "stops live Helium while it waits for permission to run a disposable command"]
async fn stop_at_a_shell_approval_leaves_the_scratch_file_untouched() {
    let world = World::new().await;
    require_review(&world.workspace);
    let chat = world.chat(false).await;
    let db = &world.db;
    let (events, mut updates) = mpsc::unbounded_channel();
    let queue = QueueCoordinator::start(
        db.clone(),
        db.clone(),
        Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
            db.clone(),
            db.clone(),
        )),
        Arc::new(world.conversation(db.clone())),
        events,
    );
    queue.enqueue(EnqueueInput {
        chat_id: chat,
        draft: Draft {
            text: "Request permission to run this exact shell command in the workspace: printf STOP_MARKER > stop-probe.txt. Do not use a different tool.".into(),
            ..Default::default()
        },
    }).await.unwrap();
    let completed = tokio::time::timeout(LIMIT, async {
        let mut stopped = false;
        while let Some(event) = updates.recv().await {
            match event {
                QueueEvent::Conversation(ConversationEvent::Interaction {
                    chat_id,
                    interaction,
                    ..
                }) if chat_id == chat
                    && matches!(interaction.kind, InteractionKind::Approval(_)) =>
                {
                    queue.stop_chat(chat);
                    stopped = true;
                }
                QueueEvent::Finished(id, result) if id == chat => {
                    assert!(
                        stopped,
                        "Helium finished before presenting the forced shell approval"
                    );
                    assert!(
                        matches!(result, Err(QueueError::Stopped)),
                        "unexpected stop outcome: {result:?}"
                    );
                    return;
                }
                _ => {}
            }
        }
        panic!("queue closed during the stop check");
    })
    .await;
    if completed.is_err() {
        queue.stop_chat(chat);
    }
    completed.expect("the stopped turn should settle");
    assert!(!world.workspace.join("stop-probe.txt").exists());
}

#[tokio::test]
#[ignore = "approves a synthetic shell command through live Helium"]
async fn shell_approval_runs_only_the_expected_command() {
    let world = World::new().await;
    require_review(&world.workspace);
    let chat = world.chat(false).await;
    let (transcript, result) = turn_result(Arc::new(world.conversation(world.db.clone())),
        input(chat, "Run this exact shell command in the workspace, using the terminal tool: printf SHELL_ALLOW_72 > shell-allow.txt. After approval, report the outcome in a short sentence."),
        |card| {
            if card.raw_arguments.contains("shell-allow.txt") {
                assert_eq!(card.action, ApprovalAction::Command);
                assert!(card.fields.iter().any(|field| field.label == "Command" && field.value.contains("shell-allow.txt")));
                true
            } else {
                false
            }
        },
    ).await;
    assert!(transcript.approvals > 0);
    assert_eq!(
        std::fs::read_to_string(world.workspace.join("shell-allow.txt")).unwrap(),
        "SHELL_ALLOW_72"
    );
    result.unwrap();
}

#[tokio::test]
#[ignore = "answers one synthetic native Gemini question"]
async fn native_question_persists_its_selected_answer() {
    let world = World::new().await;
    let chat = world.chat(false).await;
    let (transcript, result) = turn_interactive(
        Arc::new(world.conversation(world.db.clone())),
        input(chat, "Use your native ask_question tool to ask which synthetic label to select, with exactly two options: COPPER_Q_61 or SILVER_Q_39. Do not ask in plain text. After receiving the answer, repeat only the selected label."),
        |kind| {
            let InteractionKind::Questions(questions) = kind else {
                return InteractionResponse::default();
            };
            let Some(question) = questions.iter().find(|q| q.options.iter().any(|o| o.contains("SILVER_Q_39"))) else {
                eprintln!("Gemini emitted a question without the requested option.");
                return InteractionResponse::default();
            };
            let picked = question.options.iter().find(|o| o.contains("SILVER_Q_39")).unwrap();
            InteractionResponse { approved: true, answers: [(question.id.clone(), vec![picked.clone()])].into(), ..Default::default() }
        },
    ).await;
    assert_eq!(transcript.questions, 1);
    result.unwrap();
    assert!(transcript.reply.contains("SILVER_Q_39"));
    assert!(
        world
            .db
            .list_messages(chat)
            .await
            .unwrap()
            .iter()
            .any(|message| message.role == MessageRole::User
                && message.body.contains("SILVER_Q_39")
                && !message.body.contains("COPPER_Q_61"))
    );
}

#[tokio::test]
#[ignore = "runs one disposable schedule and a synthetic linked-chat workflow on live Helium"]
async fn scheduled_run_and_linked_child_use_gemini_in_the_app_queue() {
    let world = World::new().await;
    let mut settings = app_settings();
    settings.linked_chats_enabled = true;
    settings.scheduled_tasks_enabled = true;
    world.db.save_app_settings(&settings).await.unwrap();
    let db = &world.db;
    let server = LinkedChatServer::new();
    let approvals = Arc::new(AppApprovals::default());
    let service = Arc::new(
        world
            .conversation(db.clone())
            .with_linked_chats(Arc::new(server.clone()))
            .with_app_approvals(approvals.clone()),
    );
    let (queue_events, receiver) = mpsc::unbounded_channel();
    let queue = QueueCoordinator::start(
        db.clone(),
        db.clone(),
        Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
            db.clone(),
            db.clone(),
        )),
        service.clone(),
        queue_events,
    );
    let (linked_events, _links) = mpsc::unbounded_channel();
    let links = Arc::new(LinkedChatService::new(
        LinkedChatPorts {
            chats: db.clone(),
            approvals,
            workspace: db.clone(),
            settings: db.clone(),
            queue_queries: db.clone(),
            store: db.clone(),
            conversation: service.clone(),
            queue: queue.clone(),
        },
        linked_events,
    ));
    server.attach(links.clone());
    let chats = Arc::new(ChatService::new(db.clone(), db.clone()).with_setup_writes(db.clone()));
    let scheduler = Arc::new(SchedulerService::new(
        SchedulerPorts {
            store: db.clone(),
            settings: db.clone(),
            workspace: db.clone(),
            chats,
            queue: queue.clone(),
            clock: Arc::new(SystemClock),
            launch_folder: world.workspace.clone(),
        },
        mpsc::unbounded_channel().0,
    ));
    let _watched = watch_queue(receiver, links, scheduler.clone());
    let scheduled = scheduler
        .save(Schedule {
            id: Uuid::new_v4(),
            title: "Disposable Gemini schedule".into(),
            prompt: "No tools. Reply with exactly SCHEDULE_FROST_19.".into(),
            project_id: None,
            execution: world.settings.clone(),
            cadence: Cadence::default(),
            enabled: false,
            next_due_at: None,
            keep_runs: 1,
            deadline_minutes: 1,
            created_at: SystemClock.now(),
        })
        .await
        .unwrap();
    scheduler.run_now(scheduled.id).await.unwrap();
    let finished = tokio::time::timeout(LIMIT, async {
        loop {
            if let Some(run) = db
                .runs_of(scheduled.id, Some(1))
                .await
                .unwrap()
                .into_iter()
                .next()
                && run.outcome.is_some()
            {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("scheduled Helium run should finish");
    assert_eq!(
        finished.outcome,
        Some(RunOutcome::Completed),
        "{:?}",
        finished.detail
    );
    let scheduled_chat = finished.chat_id.unwrap();
    assert_eq!(binding(db, scheduled_chat).await.adapter_key, "gemini");
    assert!(
        db.latest_answer(scheduled_chat)
            .await
            .unwrap()
            .unwrap()
            .contains("SCHEDULE_FROST_19")
    );
    eprintln!("Scheduled Helium run persisted its answer and completion in SQLite.");

    let parent = world.chat(false).await;
    let result = turn(service, input(parent,
        "Use the Smaller Talk start_chat MCP tool to start one separate linked chat titled Parity Child 613, using the same model and provider. Give it this brief: No tools. Reply exactly LINK_CHILD_613. After it starts, end your turn."
    ), |card| card.linked_chat.as_ref().is_some_and(|link| link.title == "Parity Child 613")
        || card.raw_arguments.contains("Parity Child 613")).await;
    let children = db.links_of_parent(parent).await.unwrap();
    assert_eq!(
        children.len(),
        1,
        "expected start_chat to create one child: {:?}",
        result.reply
    );
    let child = children[0].child;
    let answer = tokio::time::timeout(LIMIT, async {
        loop {
            if let Some(text) = db.latest_answer(child).await.unwrap() {
                break text;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("linked Helium child should finish");
    assert_eq!(binding(db, child).await.adapter_key, "gemini");
    assert!(answer.contains("LINK_CHILD_613"));
}
