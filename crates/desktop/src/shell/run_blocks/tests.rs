//! The view over a real database and queue, with a runner the test drives by hand.

use super::*;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use smaller_talk_database::{
    SqliteChatStore, SqliteUnitOfWork, create_empty_database, migrate_existing, open_existing,
};
use smaller_talk_infrastructure::{
    AgentRouter, ClaudeAdapter, CliTextGenerator, CodexAdapter, GitRepositoryReader,
    LocalAttachments, LocalDiagnostics, LocalDiagnosticsConfig,
};
use std::sync::Mutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Default)]
struct FakeControl {
    calls: Mutex<Vec<String>>,
}
impl FakeControl {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}
impl RunControl for FakeControl {
    fn stop(&self) {
        self.record("stop".into());
    }
    fn kill(&self) {
        self.record("kill".into());
    }
    fn send_input(&self, bytes: Vec<u8>) {
        self.record(format!("input {:?}", String::from_utf8_lossy(&bytes)));
    }
    fn press(&self, key: TerminalKey) {
        self.record(format!("press {key:?}"));
    }
}

#[derive(Clone)]
struct StartedRun {
    request: RunRequest,
    events: UnboundedSender<RunEvent>,
    control: Arc<FakeControl>,
}

#[derive(Default)]
struct FakeRunner {
    started: Mutex<Vec<StartedRun>>,
    prepared: Mutex<usize>,
}
impl FakeRunner {
    fn prepared(&self) -> usize {
        *self.prepared.lock().unwrap()
    }
}
impl CommandRunner for FakeRunner {
    fn prepare(&self) {
        *self.prepared.lock().unwrap() += 1;
    }
    fn start(&self, request: RunRequest, events: UnboundedSender<RunEvent>) -> RunHandle {
        let control = Arc::new(FakeControl::default());
        self.started.lock().unwrap().push(StartedRun {
            request,
            events,
            control: control.clone(),
        });
        RunHandle::new(control)
    }
}

const REPLY: &str = "Run this:\n\n```bash\necho one\n```\n\nThen:\n\n```bash\necho two\n```";

pub(in crate::shell) struct Harness {
    pub runtime: tokio::runtime::Runtime,
    _folder: tempfile::TempDir,
    folder: PathBuf,
    pub store: Arc<SqliteChatStore>,
    runner: Arc<FakeRunner>,
    pub services: Services,
    queue_events: Option<UnboundedReceiver<QueueEvent>>,
    pub chat: Uuid,
    message: Uuid,
    /// The Run button setting the view opens with.
    enabled: bool,
}

impl Harness {
    pub fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().canonicalize().unwrap();
        let database = folder.join("chats.sqlite3");
        let store = runtime.block_on(async {
            create_empty_database(&database).await.unwrap();
            migrate_existing(&database).await.unwrap();
            Arc::new(SqliteChatStore::new(
                open_existing(&database).await.unwrap(),
            ))
        });
        let chats = Arc::new(
            ChatService::new(store.clone(), store.clone()).with_setup_writes(store.clone()),
        );
        let chat = runtime.block_on(chats.create_empty_chat()).unwrap().id;
        // Executables that do not exist: nothing reaches a provider.
        let missing = folder.join("no-provider");
        let router = AgentRouter::new(
            CodexAdapter::new(missing.clone()),
            ClaudeAdapter::new(missing),
        );
        let runner = Arc::new(FakeRunner::default());
        let settings = Arc::new(SettingsService::new(store.clone(), store.clone()));
        let instructions = Arc::new(InstructionService::new(
            store.clone(),
            store.clone(),
            store.clone(),
        ));
        let skills = Arc::new(SkillService::new(router.clone()));
        let conversation = Arc::new(ConversationService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            router.clone(),
            folder.clone(),
        ));
        let (queue_output, queue_events) = mpsc::unbounded_channel();
        let queue = runtime.block_on(async {
            QueueCoordinator::start(
                store.clone(),
                store.clone(),
                Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
                    store.clone(),
                    store.clone(),
                )),
                conversation.clone(),
                queue_output,
            )
        });
        let generator: Arc<dyn TextGenerator> = Arc::new(CliTextGenerator::new(
            router.clone(),
            folder.join("rewrite"),
            vec![],
        ));
        let log = Arc::new(LocalDiagnostics::new(
            LocalDiagnosticsConfig {
                dir: folder.join("diagnostics"),
                bundle_dir: folder.join("logs"),
                app_version: "test".into(),
                claude_home: None,
                codex_home: None,
            },
            router.clone(),
        ));
        let services = Services {
            diagnostics: Arc::new(DiagnosticsService::new(
                store.clone(),
                store.clone(),
                store.clone(),
                store.clone(),
                log,
                generator.clone(),
            )),
            plans: store.clone(),
            delegations: store.clone(),
            skills,
            skill_queries: store.clone(),
            display: store.clone(),
            rewriter: Arc::new(RewriteService::new(generator, store.clone(), store.clone())),
            settings,
            instructions,
            providers: router,
            repositories: Arc::new(GitRepositoryReader::new("git".into(), "gh".into())),
            runner: runner.clone(),
            launch_folder: folder.clone(),
            chats: chats.clone(),
            conversation,
            queue: queue.clone(),
            workspace: Arc::new(WorkspaceService::new(store.clone(), store.clone())),
            attachments: Arc::new(LocalAttachments::new(folder.join("attachments"))),
            links: store.clone(),
            extension: None,
            panels: Vec::new(),
            runtime: runtime.handle().clone(),
            scheduler: Arc::new(SchedulerService::new(
                SchedulerPorts {
                    store: store.clone(),
                    settings: store.clone(),
                    workspace: store.clone(),
                    chats: chats.clone(),
                    queue: queue.clone(),
                    clock: Arc::new(SystemClock),
                    launch_folder: folder.clone(),
                },
                mpsc::unbounded_channel().0,
            )),
            app_approvals: None,
            speech: crate::shell::SpeechServices::unavailable(),
        };
        Self {
            runtime,
            _folder: temp,
            folder,
            store,
            runner,
            services,
            queue_events: Some(queue_events),
            chat,
            message: Uuid::new_v4(),
            enabled: true,
        }
    }

    /// A window showing the chat, whose last message is `reply`.
    pub fn open<'a>(
        &mut self,
        reply: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<ChatsView>, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_base::init(cx);
            crate::rich_text::bind_keys(cx);
        });
        let services = self.services.clone();
        let chats = self.runtime.block_on(services.chats.list_chats()).unwrap();
        let session = SessionState {
            open_tabs: vec![self.chat.to_string()],
            active_tab: Some(self.chat.to_string()),
            ..Default::default()
        };
        let settings = AppSettings {
            run_commands_enabled: self.enabled,
            ..Default::default()
        };
        let queue_events = self.queue_events.take().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            ChatsView::new(
                services,
                chats,
                vec![],
                session,
                settings,
                ServiceEvents {
                    queue: queue_events,
                    linked: mpsc::unbounded_channel().1,
                    schedules: mpsc::unbounded_channel().1,
                    extension: mpsc::unbounded_channel().1,
                },
                cx,
            )
        });
        let (chat, message) = (self.chat, self.message);
        wait(&view, cx, |v| v.states[&chat].loaded);
        view.update(cx, |v, cx| {
            v.apply_conversation(
                ConversationEvent::AssistantMessage(Message {
                    id: message,
                    chat_id: chat,
                    role: MessageRole::Assistant,
                    body: reply.into(),
                    created_at: chrono::Utc::now(),
                }),
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn blocks(&self, view: &Entity<ChatsView>, cx: &mut VisualTestContext) -> Vec<RunBlock> {
        let (chat, message) = (self.chat, self.message);
        view.update(cx, |v, _| {
            let body = v.states[&chat]
                .messages
                .iter()
                .find(|m| m.id == message)
                .map(|m| m.body.clone())
                .unwrap();
            v.run_blocks(chat, message, &parse_markdown(&body))
        })
    }

    fn run_first(&self, view: &Entity<ChatsView>, cx: &mut VisualTestContext) -> StartedRun {
        let candidate = self.blocks(view, cx).remove(0).candidate;
        let chat = self.chat;
        view.update(cx, |v, cx| v.run_command(chat, &candidate, cx));
        cx.run_until_parked();
        self.runner.started.lock().unwrap().last().unwrap().clone()
    }

    /// Messages stored for the chat or still queued for it.
    pub(in crate::shell) fn sent(&self) -> Vec<String> {
        self.runtime.block_on(async {
            let mut sent: Vec<String> = self
                .store
                .queue(self.chat)
                .await
                .unwrap()
                .entries
                .into_iter()
                .map(|e| e.draft.text)
                .collect();
            if sent.is_empty() {
                sent = self
                    .services
                    .conversation
                    .list_messages(self.chat)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|m| m.body)
                    .collect();
            }
            sent
        })
    }
}

pub(in crate::shell) fn wait(
    view: &Entity<ChatsView>,
    cx: &mut VisualTestContext,
    done: impl Fn(&ChatsView) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if view.read_with(cx, |v, _| done(v)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the view never got there"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run_of<'a>(view: &'a ChatsView, chat: &Uuid) -> &'a CommandRun {
    view.states[chat].runs.values().next().expect("a run")
}

fn output(run: &StartedRun, lines: usize, line_mode: bool) {
    let tail: Vec<_> = (1..=lines).map(|i| format!("line {i}")).collect();
    run.events
        .send(RunEvent::Output {
            tail: tail.join("\n"),
            total_lines: lines,
            line_mode,
        })
        .unwrap();
}

fn exit(run: &StartedRun, status: RunStatus, text: &str) {
    run.events
        .send(RunEvent::Exited {
            status,
            text: text.into(),
        })
        .unwrap();
}

pub(in crate::shell) fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn buttons_follow_the_setting_the_turn_and_the_running_command(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    let buttons = |harness: &Harness, cx: &mut VisualTestContext| {
        harness
            .blocks(&view, cx)
            .iter()
            .map(|b| b.button)
            .collect::<Vec<_>>()
    };
    assert_eq!(buttons(&harness, cx), [Some(RunButton::Run); 2]);
    // The last block may still be arriving while a turn runs.
    view.update(cx, |v, _| {
        v.states.get_mut(&chat).unwrap().activity = Some(Activity::Working);
    });
    assert_eq!(buttons(&harness, cx), [Some(RunButton::Run), None]);
    view.update(cx, |v, _| v.states.get_mut(&chat).unwrap().activity = None);

    let run = harness.run_first(&view, cx);
    assert_eq!(run.request.command, "echo one");
    assert_eq!(run.request.folder, harness.folder);
    assert_eq!(
        buttons(&harness, cx),
        [Some(RunButton::Stop), Some(RunButton::Waiting)]
    );
    // One command at a time.
    let second = harness.blocks(&view, cx).remove(1).candidate;
    view.update(cx, |v, cx| v.run_command(chat, &second, cx));
    assert_eq!(harness.runner.started.lock().unwrap().len(), 1);

    view.update(cx, |v, _| v.app_settings.run_commands_enabled = false);
    assert_eq!(buttons(&harness, cx), [Some(RunButton::Stop), None]);
    exit(&run, RunStatus::Stopped, "");
    wait(&view, cx, |v| !v.states[&chat].command_running());
    assert_eq!(buttons(&harness, cx), [None, None]);
}

#[gpui::test]
fn a_finished_command_is_queued_as_the_users_message(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    let run = harness.run_first(&view, cx);
    output(&run, 1, true);
    exit(&run, RunStatus::Exited(1), "boom");
    wait(&view, cx, |v| run_of(v, &chat).delivery == Delivery::Sent);
    let expected = format!("Folder: {}\nExit: 1\n", harness.folder.display());
    assert!(
        harness.sent().iter().any(|text| {
            text.starts_with("# Command result:\n\n")
                && text.contains("```bash\necho one\n```")
                && text.contains(&expected)
                && text.contains("```text\nboom\n```")
        }),
        "{:?}",
        harness.sent()
    );
    // The transcript shows a chip, never the message text.
    let shown = view.update(cx, |v, _| {
        v.displayed_response(&Message {
            id: Uuid::new_v4(),
            chat_id: chat,
            role: MessageRole::User,
            body: harness.sent().remove(0),
            created_at: chrono::Utc::now(),
        })
    });
    assert!(shown.0.is_empty());
    assert!(shown.1.is_some());
}

#[gpui::test]
fn a_stopped_command_is_sent_only_when_asked(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    let run = harness.run_first(&view, cx);
    let key = view.read_with(cx, |v, _| *v.states[&chat].runs.keys().next().unwrap());
    view.update(cx, |v, cx| v.stop_command(chat, key, cx));
    assert_eq!(run.control.calls(), ["stop"]);
    exit(&run, RunStatus::Stopped, "partial");
    wait(&view, cx, |v| !v.states[&chat].command_running());
    assert!(view.read_with(cx, |v, _| run_of(v, &chat).sendable()));
    assert!(harness.sent().is_empty());
    view.update(cx, |v, cx| v.send_result(chat, key, cx));
    wait(&view, cx, |v| run_of(v, &chat).delivery == Delivery::Sent);
    assert!(harness.sent()[0].contains("Exit: stopped by the user"));
}

#[gpui::test]
fn a_result_that_cannot_be_queued_stays_available(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    let run = harness.run_first(&view, cx);
    // The queue refuses archived chats.
    harness
        .runtime
        .block_on(harness.services.chats.set_archived(chat, true))
        .unwrap();
    output(&run, 1, true);
    exit(&run, RunStatus::Exited(0), "kept");
    wait(&view, cx, |v| {
        matches!(run_of(v, &chat).delivery, Delivery::Failed(_))
    });
    view.read_with(cx, |v, _| {
        let run = run_of(v, &chat);
        assert!(run.sendable());
        assert_eq!(run.finished.as_ref().unwrap().text, "kept");
        assert_eq!(run.tail, "line 1");
    });
    harness
        .runtime
        .block_on(harness.services.chats.set_archived(chat, false))
        .unwrap();
    let key = view.read_with(cx, |v, _| *v.states[&chat].runs.keys().next().unwrap());
    view.update(cx, |v, cx| v.send_result(chat, key, cx));
    wait(&view, cx, |v| run_of(v, &chat).delivery == Delivery::Sent);
    assert!(harness.sent()[0].contains("```text\nkept\n```"));
}

#[gpui::test]
fn a_running_command_keeps_its_chat_until_it_ends(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    wait(&view, cx, |v| v.queues.contains_key(&chat));
    assert!(view.read_with(cx, |v, _| v.archive_eligible(chat)));
    let run = harness.run_first(&view, cx);
    assert!(!view.read_with(cx, |v, _| v.archive_eligible(chat)));
    view.update(cx, |v, cx| v.close_tab(chat, cx));
    view.read_with(cx, |v, _| {
        assert!(v.states[&chat].loaded);
        assert!(!v.states[&chat].messages.is_empty());
        assert!(v.states[&chat].command_running());
    });
    assert!(
        run.control.calls().is_empty(),
        "closing the tab leaves it be"
    );
    exit(&run, RunStatus::Stopped, "");
    wait(&view, cx, |v| !v.states[&chat].loaded);
    view.read_with(cx, |v, _| {
        assert!(v.states[&chat].messages.is_empty());
        assert_eq!(v.states[&chat].rich.capacity(), 0);
        // The run is kept for when the chat is opened again.
        assert_eq!(v.states[&chat].runs.len(), 1);
    });
}

#[gpui::test]
fn deleting_a_chat_and_quitting_kill_running_commands(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    let run = harness.run_first(&view, cx);
    view.update(cx, |v, _| v.kill_commands());
    assert_eq!(run.control.calls(), ["kill"]);
    view.update(cx, |v, cx| v.apply_event(UiEvent::Deleted(chat), cx));
    assert_eq!(run.control.calls(), ["kill", "kill"]);
    // Late events for the deleted chat change nothing.
    exit(&run, RunStatus::Exited(0), "late");
    std::thread::sleep(Duration::from_millis(20));
    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.states.contains_key(&chat)));
}

#[gpui::test]
fn the_panel_shows_the_last_lines_and_expands_after_the_run(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open("```bash\necho one\n```", cx);
    let chat = harness.chat;
    assert!(cx.debug_bounds("run-panel").is_none());
    click("run-button-Run", cx);
    let run = harness.runner.started.lock().unwrap()[0].clone();
    let height = |cx: &mut VisualTestContext| cx.debug_bounds("run-panel").unwrap().size.height;
    let empty = height(cx);
    output(&run, 5, true);
    wait(&view, cx, |v| run_of(v, &chat).total_lines == 5);
    assert_eq!(height(cx) - empty, px(5. * LINE_HEIGHT + 8.));
    output(&run, 40, true);
    wait(&view, cx, |v| run_of(v, &chat).total_lines == 40);
    let running = height(cx);
    assert_eq!(running - empty, px(SHOWN_LINES as f32 * LINE_HEIGHT + 8.));
    view.read_with(cx, |v, _| {
        assert!(run_of(v, &chat).shown().starts_with("line 26\n"));
        assert_eq!(
            run_of(v, &chat).status_text(),
            "Running · last 15 of 40 lines"
        );
    });
    exit(&run, RunStatus::Stopped, "");
    wait(&view, cx, |v| !v.states[&chat].command_running());
    let finished = height(cx);
    assert!(finished < running, "the answer row is gone");
    let key = view.read_with(cx, |v, _| *v.states[&chat].runs.keys().next().unwrap());
    view.update(cx, |v, cx| v.toggle_run_output(chat, key, cx));
    cx.run_until_parked();
    assert_eq!(height(cx) - finished, px(25. * LINE_HEIGHT));
}

#[gpui::test]
fn prompts_are_answered_with_the_buttons_and_the_input_line(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open("```bash\necho one\n```", cx);
    let chat = harness.chat;
    click("run-button-Run", cx);
    let run = harness.runner.started.lock().unwrap()[0].clone();
    output(&run, 1, true);
    wait(&view, cx, |v| run_of(v, &chat).total_lines == 1);
    click("run-yes", cx);
    let key = view.read_with(cx, |v, _| *v.states[&chat].runs.keys().next().unwrap());
    view.update(cx, |v, _| v.answer_command(chat, key, false));

    click("run-input", cx);
    cx.simulate_input("Ada");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    // A prompt reading single keys gets no newline after the key.
    output(&run, 2, false);
    wait(&view, cx, |v| !run_of(v, &chat).line_mode);
    click("run-yes", cx);
    view.update(cx, |v, _| v.answer_command(chat, key, false));
    click("run-input", cx);
    cx.simulate_input("b");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        run.control.calls(),
        [
            r#"input "y\n""#,
            r#"input "n\n""#,
            r#"input "Ada\n""#,
            r#"input "y""#,
            r#"input "n""#,
            r#"input "b\r""#,
        ]
    );
    exit(&run, RunStatus::Stopped, "");
    wait(&view, cx, |v| !v.states[&chat].command_running());
    assert!(cx.debug_bounds("run-input").is_none());
}

#[gpui::test]
fn pickers_get_arrows_when_reading_keys_and_enter_always(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open("```bash\necho one\n```", cx);
    let chat = harness.chat;
    click("run-button-Run", cx);
    let run = harness.runner.started.lock().unwrap()[0].clone();
    output(&run, 1, true);
    wait(&view, cx, |v| run_of(v, &chat).total_lines == 1);
    assert!(cx.debug_bounds("run-up").is_none());
    assert!(cx.debug_bounds("run-down").is_none());
    click("run-enter", cx);
    // Return on the empty line answers a prompt with its default.
    click("run-input", cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    output(&run, 2, false);
    wait(&view, cx, |v| !run_of(v, &chat).line_mode);
    click("run-up", cx);
    click("run-down", cx);
    click("run-enter", cx);
    click("run-input", cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        run.control.calls(),
        [
            "press Enter",
            r#"input "\n""#,
            "press Up",
            "press Down",
            "press Enter",
            r#"input "\r""#,
        ]
    );
    exit(&run, RunStatus::Stopped, "");
    wait(&view, cx, |v| !v.states[&chat].command_running());
    assert!(cx.debug_bounds("run-enter").is_none());
}

#[gpui::test]
fn the_runner_is_not_prepared_while_the_setting_is_off(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    harness.enabled = false;
    let (view, cx) = harness.open(REPLY, cx);
    assert_eq!(harness.runner.prepared(), 0);
    let mut settings = view.read_with(cx, |v, _| v.app_settings.clone());
    settings.run_commands_enabled = true;
    let failed = UiEvent::GlobalSaved(settings.clone(), Err("disk full".into()));
    view.update(cx, |v, cx| v.apply_event(failed, cx));
    assert_eq!(harness.runner.prepared(), 0);
    view.update(cx, |v, cx| {
        v.apply_event(UiEvent::GlobalSaved(settings, Ok(())), cx)
    });
    assert_eq!(harness.runner.prepared(), 1);
}

#[gpui::test]
fn the_runner_is_prepared_at_launch_when_the_setting_is_on(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    harness.open(REPLY, cx);
    assert_eq!(harness.runner.prepared(), 1);
}

#[gpui::test]
fn a_command_whose_block_is_not_shown_keeps_its_stop_button(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let (chat, message) = (harness.chat, harness.message);
    let run = harness.run_first(&view, cx);
    // The shortened response leaves both blocks out.
    view.update(cx, |v, cx| {
        let model = ExecutionSettings {
            model: Some("short".into()),
            ..Default::default()
        };
        let provider = model.provider;
        v.app_settings.rewrite_model = Some(model);
        v.rewriting.sources.insert(message, REPLY.into());
        let mut variant = ResponseVariant {
            message_id: message,
            source_hash: source_hash("earlier reply"),
            provider,
            model: "short".into(),
            prompt_version: REWRITE_PROMPT_VERSION,
            text: "Run the two commands.".into(),
        };
        v.rewrite_result(chat, message, Ok(variant.clone()), cx);
        assert!(!v.showing_shortened(message));
        variant.source_hash = source_hash(REPLY);
        v.rewrite_result(chat, message, Ok(variant), cx);
        assert!(v.showing_shortened(message));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("run-panel").is_some());
    click("run-button-Stop", cx);
    assert_eq!(run.control.calls(), ["stop"]);
    exit(&run, RunStatus::Stopped, "partial");
    wait(&view, cx, |v| !v.states[&chat].command_running());
    // A stopped result can still be sent from there, after which the panel goes.
    let key = view.read_with(cx, |v, _| *v.states[&chat].runs.keys().next().unwrap());
    assert!(cx.debug_bounds("run-panel").is_some());
    view.update(cx, |v, cx| v.send_result(chat, key, cx));
    wait(&view, cx, |v| run_of(v, &chat).delivery == Delivery::Sent);
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(cx.debug_bounds("run-panel").is_none());
}

#[gpui::test]
fn a_failed_turn_leaves_a_command_result_out_of_the_composer(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let (view, cx) = harness.open(REPLY, cx);
    let chat = harness.chat;
    let run = harness.run_first(&view, cx);
    exit(&run, RunStatus::Exited(0), "done");
    wait(&view, cx, |v| run_of(v, &chat).delivery == Delivery::Sent);
    // There is no provider, so the turn the result starts fails.
    let failed = |v: &ChatsView| {
        let state = &v.states[&chat];
        state.loaded && state.activity.is_none() && state.error.is_some()
    };
    wait(&view, cx, failed);
    let untouched = |view: &Entity<ChatsView>, cx: &mut VisualTestContext| {
        view.read_with(cx, |v, cx| {
            let state = &v.states[&chat];
            assert!(
                state
                    .messages
                    .iter()
                    .any(|m| crate::run::parse_result(&m.body).is_some()),
                "the result was stored"
            );
            assert_eq!(state.composer.read(cx).content(), "");
            assert_eq!(state.retry_of, None);
        });
    };
    untouched(&view, cx);
    // The failed entry stays queued. Once it is removed, loading the chat again finds a
    // failed turn whose message is no longer queued, which is put back if it was typed.
    let entry = view.read_with(cx, |v, _| v.queues[&chat].entries[0].id);
    harness.services.queue.remove(RemoveQueueInput {
        chat_id: chat,
        entry_id: entry,
    });
    wait(&view, cx, |v| v.queues[&chat].entries.is_empty());
    view.update(cx, |v, cx| v.close_tab(chat, cx));
    wait(&view, cx, |v| !v.states[&chat].loaded);
    view.update(cx, |v, cx| {
        v.states.get_mut(&chat).unwrap().error = None;
        v.open_chat(chat, None, cx);
    });
    wait(&view, cx, failed);
    untouched(&view, cx);
}
