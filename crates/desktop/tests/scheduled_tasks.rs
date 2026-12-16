//! Scheduled tasks end to end: the real scheduler, queue and SQLite store, scripted agents,
//! and a clock the test moves by hand.
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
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
    /// Ask the user a question and wait for the answer, as an approval would.
    fn ask(&self) {
        self.events
            .send(ExecutionEvent::Interaction(Interaction {
                id: "question-1".into(),
                title: "Which one?".into(),
                kind: InteractionKind::Questions(vec![Question {
                    id: "q".into(),
                    prompt: "Which one?".into(),
                    options: vec![],
                    multiple: false,
                    secret: false,
                }]),
                deferred: false,
            }))
            .unwrap();
    }
}

struct Agent(mpsc::UnboundedSender<Run>);

#[async_trait]
impl ExecutionAdapter for Agent {
    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        Ok(ProviderCapabilities {
            provider,
            models: vec![ModelCapability {
                id: "test-model".into(),
                label: "Test".into(),
                efforts: vec!["low".into()],
                default_effort: Some("low".into()),
                images: true,
                is_default: true,
            }],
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
        _: mpsc::UnboundedReceiver<InteractionResponse>,
        _: mpsc::UnboundedReceiver<SteerCommand>,
    ) -> Result<(), ExecutionError> {
        let (finish, receiver) = oneshot::channel();
        self.0
            .send(Run {
                request,
                events,
                finish,
            })
            .unwrap_or_else(|_| panic!("test stopped"));
        receiver
            .await
            .unwrap_or(Err("dropped".into()))
            .map_err(ExecutionError::new)
    }
}

/// Wall-clock time that moves only when the test says. A sleep reports how long it was asked
/// for and returns when the test resumes it.
struct ManualClock {
    now: Mutex<DateTime<Utc>>,
    sleeps: mpsc::UnboundedSender<Duration>,
    resume: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
}

#[async_trait]
impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
    async fn sleep(&self, duration: Duration) {
        let _ = self.sleeps.send(duration);
        self.resume.lock().await.recv().await;
    }
    fn next_due(&self, cadence: &Cadence, after: DateTime<Utc>) -> DateTime<Utc> {
        cadence.next_due(after, &Utc)
    }
    fn stamp(&self, at: DateTime<Utc>) -> String {
        at.format("%b %-d, %H:%M").to_string()
    }
}

fn at(day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, hour, minute, second)
        .unwrap()
}

struct Setup {
    db: Arc<SqliteChatStore>,
    queue: QueueCoordinator,
    linked: Arc<LinkedChatService>,
    scheduler: Arc<SchedulerService>,
    chats: Arc<ChatService>,
    clock: Arc<ManualClock>,
    runs: mpsc::UnboundedReceiver<Run>,
    notices: mpsc::UnboundedReceiver<ScheduleEvent>,
    sleeps: mpsc::UnboundedReceiver<Duration>,
    resume: mpsc::UnboundedSender<()>,
    _events: mpsc::UnboundedReceiver<QueueEvent>,
    path: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

async fn setup(enabled: bool) -> Setup {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let db = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    db.save_app_settings(&AppSettings {
        scheduled_tasks_enabled: enabled,
        linked_chats_enabled: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let (tx, runs) = mpsc::unbounded_channel();
    let conversation = Arc::new(
        ConversationService::new(
            db.clone(),
            db.clone(),
            db.clone(),
            db.clone(),
            Arc::new(Agent(tx)),
            temp.path().into(),
        )
        .with_workspace(db.clone(), db.clone())
        .with_accepted_input_writes(db.clone())
        .with_settings(db.clone())
        .with_display(db.clone()),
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
    let linked = Arc::new(LinkedChatService::new(
        LinkedChatPorts {
            chats: db.clone(),
            messages: db.clone(),
            workspace: db.clone(),
            settings: db.clone(),
            display: db.clone(),
            queue_queries: db.clone(),
            store: db.clone(),
            conversation,
            queue: queue.clone(),
            approvals: Default::default(),
        },
        mpsc::unbounded_channel().0,
    ));
    let (linked_watched, scheduler_input) = mpsc::unbounded_channel();
    linked.watch(coordinator_events, linked_watched);
    let chats = Arc::new(ChatService::new(db.clone(), db.clone()).with_setup_writes(db.clone()));
    let (sleeps_tx, sleeps) = mpsc::unbounded_channel();
    let (resume, resume_rx) = mpsc::unbounded_channel();
    let clock = Arc::new(ManualClock {
        now: Mutex::new(at(9, 8, 0, 0)),
        sleeps: sleeps_tx,
        resume: tokio::sync::Mutex::new(resume_rx),
    });
    let (notices_tx, notices) = mpsc::unbounded_channel();
    let scheduler = Arc::new(SchedulerService::new(
        SchedulerPorts {
            store: db.clone(),
            settings: db.clone(),
            workspace: db.clone(),
            chats: chats.clone(),
            queue: queue.clone(),
            clock: clock.clone(),
            launch_folder: temp.path().into(),
        },
        notices_tx,
    ));
    scheduler.recover().await.unwrap();
    let (watched, events) = mpsc::unbounded_channel();
    scheduler.watch(scheduler_input, watched);
    Setup {
        db,
        queue,
        linked,
        scheduler,
        chats,
        clock,
        runs,
        notices,
        sleeps,
        resume,
        _events: events,
        path,
        _temp: temp,
    }
}

fn execution() -> ExecutionSettings {
    ExecutionSettings {
        provider: Provider::Codex,
        model: Some("test-model".into()),
        effort: Some("low".into()),
        plan_mode: true,
        permissions: [(Provider::Codex, PermissionMode::FullAccess)].into(),
    }
}

impl Setup {
    fn set_time(&self, time: DateTime<Utc>) {
        *self.clock.now.lock().unwrap() = time;
    }

    async fn schedule(&self, title: &str, cadence: Cadence) -> Schedule {
        self.scheduler
            .save(Schedule {
                id: Uuid::new_v4(),
                title: title.into(),
                prompt: format!("Do the {title} task"),
                project_id: None,
                execution: execution(),
                cadence,
                enabled: true,
                next_due_at: None,
                keep_runs: DEFAULT_KEEP_RUNS,
                deadline_minutes: DEFAULT_DEADLINE_MINUTES,
                created_at: self.clock.now(),
            })
            .await
            .unwrap()
    }

    async fn next_run(&mut self) -> Run {
        tokio::time::timeout(Duration::from_secs(5), self.runs.recv())
            .await
            .expect("a turn should start")
            .unwrap()
    }

    async fn no_run(&mut self) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.scheduler.settled().await;
        assert!(self.runs.try_recv().is_err(), "no turn should start");
    }

    async fn runs_of(&self, schedule: Uuid) -> Vec<ScheduleRun> {
        self.db.runs_of(schedule).await.unwrap()
    }

    /// Wait until the newest run of `schedule` has an outcome, and return it.
    async fn outcome(&self, schedule: Uuid) -> ScheduleRun {
        for _ in 0..500 {
            if let Some(run) = self.runs_of(schedule).await.into_iter().next()
                && run.outcome.is_some()
            {
                self.scheduler.settled().await;
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the run should finish: {:?}", self.runs_of(schedule).await);
    }

    async fn next_due(&self, schedule: Uuid) -> Option<DateTime<Utc>> {
        self.db
            .find_schedule(schedule)
            .await
            .unwrap()
            .unwrap()
            .next_due_at
    }

    fn started(&mut self) -> Option<ScheduledChat> {
        while let Ok(notice) = self.notices.try_recv() {
            if let ScheduleEvent::RunStarted(run) = notice {
                return Some(run.schedule);
            }
        }
        None
    }
}

const NINE: Cadence = Cadence::Daily { hour: 9, minute: 0 };

#[tokio::test]
async fn a_run_creates_a_chat_and_records_its_outcome() {
    let mut setup = setup(true).await;
    setup.set_time(at(9, 8, 59, 0));
    let schedule = setup.schedule("Morning", NINE).await;
    assert_eq!(setup.next_due(schedule.id).await, Some(at(9, 9, 0, 0)));
    assert_eq!(
        setup.scheduler.tick().await,
        Some(Duration::from_secs(60)),
        "sleeps in steps of a minute"
    );
    setup.no_run().await;

    // A step and a little sleep late is still on time.
    setup.set_time(at(9, 9, 1, 30));
    setup.scheduler.tick().await;
    let run = setup.next_run().await;
    let chat = run.chat();
    assert_eq!(run.request.prompt, "Do the Morning task");
    let started = setup.started().expect("the window learns of the chat");
    assert_eq!(started.chat_id, chat);
    assert_eq!(started.schedule_title, "Morning");
    let stored = setup.chats.find_chat(chat).await.unwrap().unwrap();
    assert_eq!(stored.title, "Morning · Dec 9, 09:01");
    let preferences = setup.db.preferences(chat).await.unwrap();
    assert!(!preferences.execution.plan_mode, "never Plan mode");
    assert_eq!(
        preferences.execution.permission_mode(),
        PermissionMode::FullAccess
    );
    assert_eq!(
        setup.scheduler.scheduled_chat(chat).await.unwrap(),
        Some(started)
    );

    run.answer("Done.");
    let finished = setup.outcome(schedule.id).await;
    assert_eq!(finished.outcome, Some(RunOutcome::Completed));
    assert_eq!(finished.chat_id, Some(chat));
    assert_eq!(finished.due_at, at(9, 9, 0, 0));
    assert_eq!(setup.next_due(schedule.id).await, Some(at(10, 9, 0, 0)));

    // Run now in the same minute: a title the sidebar can tell apart.
    setup.set_time(at(9, 9, 1, 50));
    setup.scheduler.run_now(schedule.id).await.unwrap();
    let again = setup.next_run().await;
    let chats = setup.chats.clone();
    let title = |chat| {
        let chats = chats.clone();
        async move { chats.find_chat(chat).await.unwrap().unwrap().title }
    };
    assert_eq!(title(again.chat()).await, "Morning · Dec 9, 09:01 (2)");
    again.answer("Done.");
    setup.outcome(schedule.id).await;
    // The next minute has the short title again.
    setup.set_time(at(9, 9, 2, 10));
    setup.scheduler.run_now(schedule.id).await.unwrap();
    let later = setup.next_run().await;
    assert_eq!(title(later.chat()).await, "Morning · Dec 9, 09:02");
    later.answer("Done.");
    setup.outcome(schedule.id).await;
}

#[tokio::test]
async fn runs_missed_while_asleep_are_recorded_and_not_caught_up() {
    let mut setup = setup(true).await;
    let schedule = setup
        .schedule(
            "Hourly",
            Cadence::EveryHours {
                hours: 1,
                minute: 0,
            },
        )
        .await;
    assert_eq!(setup.next_due(schedule.id).await, Some(at(9, 9, 0, 0)));
    // The Mac slept from before 09:00 until 17:20: eight due times passed.
    setup.set_time(at(9, 17, 20, 0));
    setup.scheduler.tick().await;
    setup.no_run().await;
    let runs = setup.runs_of(schedule.id).await;
    assert_eq!(runs.len(), 1, "one missed run, not a burst");
    assert_eq!(runs[0].outcome, Some(RunOutcome::Missed));
    assert_eq!(runs[0].chat_id, None);
    assert_eq!(setup.next_due(schedule.id).await, Some(at(9, 18, 0, 0)));
}

#[tokio::test]
async fn a_schedule_never_overlaps_itself() {
    let mut setup = setup(true).await;
    let mut schedule = setup
        .schedule(
            "Hourly",
            Cadence::EveryHours {
                hours: 1,
                minute: 0,
            },
        )
        .await;
    // A deadline long enough for the next hour to come while the run still goes.
    schedule.deadline_minutes = 120;
    let schedule = setup.scheduler.save(schedule).await.unwrap();
    setup.set_time(at(9, 9, 0, 0));
    setup.scheduler.tick().await;
    let run = setup.next_run().await;
    setup.set_time(at(9, 10, 0, 5));
    setup.scheduler.tick().await;
    setup.no_run().await;
    let runs = setup.runs_of(schedule.id).await;
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .any(|r| r.outcome == Some(RunOutcome::Skipped) && r.due_at == at(9, 10, 0, 0))
    );
    assert_eq!(setup.next_due(schedule.id).await, Some(at(9, 11, 0, 0)));
    run.answer("Done.");
    for _ in 0..500 {
        if setup
            .runs_of(schedule.id)
            .await
            .iter()
            .all(|r| r.outcome.is_some())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        setup
            .runs_of(schedule.id)
            .await
            .iter()
            .any(|r| r.outcome == Some(RunOutcome::Completed))
    );
}

#[tokio::test]
async fn one_run_starts_at_a_time_and_a_waiting_run_gives_up_its_place() {
    let mut setup = setup(true).await;
    setup.schedule("First", NINE).await;
    setup.schedule("Second", NINE).await;
    setup.set_time(at(9, 9, 0, 10));
    setup.scheduler.tick().await;
    let one = setup.next_run().await;
    setup.no_run().await;
    // The first run asks the user something: the second may start.
    one.ask();
    let two = setup.next_run().await;
    assert_ne!(two.chat(), one.chat());
    let schedule_of = |chat: Uuid| {
        let scheduler = setup.scheduler.clone();
        async move {
            scheduler
                .scheduled_chat(chat)
                .await
                .unwrap()
                .unwrap()
                .schedule_id
        }
    };
    let (first, second) = (schedule_of(one.chat()).await, schedule_of(two.chat()).await);
    assert_ne!(first, second);
    two.answer("Two.");
    assert_eq!(
        setup.outcome(second).await.outcome,
        Some(RunOutcome::Completed)
    );
    // The user answers it; it ends on its own.
    one.events
        .send(ExecutionEvent::InteractionResolved("question-1".into()))
        .unwrap();
    one.answer("One.");
    assert_eq!(
        setup.outcome(first).await.outcome,
        Some(RunOutcome::Completed)
    );
}

#[tokio::test]
async fn a_run_past_its_deadline_is_stopped_and_recorded_as_timed_out() {
    let mut setup = setup(true).await;
    let schedule = setup.schedule("Slow", NINE).await;
    setup.set_time(at(9, 9, 0, 0));
    let step = setup.scheduler.tick().await;
    assert_eq!(step, Some(Duration::from_secs(60)));
    let run = setup.next_run().await;
    // Waiting for the user does not hold the deadline off.
    run.ask();
    setup.set_time(at(9, 9, 29, 30));
    assert_eq!(
        setup.scheduler.tick().await,
        Some(Duration::from_secs(30)),
        "wakes for the deadline"
    );
    setup.set_time(at(9, 9, 30, 0));
    setup.scheduler.tick().await;
    let finished = setup.outcome(schedule.id).await;
    assert_eq!(finished.outcome, Some(RunOutcome::TimedOut));
    drop(run);
}

#[tokio::test]
async fn an_interrupted_run_is_recorded_and_not_retried_after_restart() {
    let mut setup = setup(true).await;
    let schedule = setup.schedule("Quit", NINE).await;
    setup.set_time(at(9, 9, 0, 0));
    setup.scheduler.tick().await;
    let run = setup.next_run().await;
    let chat = run.chat();

    // The app quits mid-run and starts again: a new scheduler on the same database.
    let db = Arc::new(SqliteChatStore::new(
        open_existing(&setup.path).await.unwrap(),
    ));
    let restarted = SchedulerService::new(
        SchedulerPorts {
            store: db.clone(),
            settings: db.clone(),
            workspace: db.clone(),
            chats: setup.chats.clone(),
            queue: setup.queue.clone(),
            clock: setup.clock.clone(),
            launch_folder: std::env::temp_dir(),
        },
        mpsc::unbounded_channel().0,
    );
    setup.set_time(at(9, 9, 5, 0));
    assert_eq!(restarted.recover().await.unwrap(), 1);
    restarted.tick().await;
    let runs = setup.runs_of(schedule.id).await;
    assert_eq!(runs.len(), 1, "not retried");
    assert_eq!(runs[0].outcome, Some(RunOutcome::Interrupted));
    assert_eq!(runs[0].chat_id, Some(chat), "its chat is kept");
    assert_eq!(setup.next_due(schedule.id).await, Some(at(10, 9, 0, 0)));
    setup.no_run().await;
    drop(run);
}

#[tokio::test]
async fn retention_deletes_old_run_chats_except_those_the_user_wrote_in() {
    let mut setup = setup(true).await;
    let mut schedule = setup.schedule("Kept", NINE).await;
    schedule.keep_runs = 2;
    let schedule = setup.scheduler.save(schedule).await.unwrap();
    let mut chats = Vec::new();
    for minute in 0..4 {
        setup.set_time(at(9, 10, minute, 0));
        setup.scheduler.run_now(schedule.id).await.unwrap();
        let run = setup.next_run().await;
        let chat = run.chat();
        chats.push(chat);
        if minute == 0 {
            // The user writes in the first run's chat before it finishes.
            setup
                .queue
                .enqueue(EnqueueInput {
                    chat_id: chat,
                    draft: Draft {
                        text: "Keep this one".into(),
                        ..Default::default()
                    },
                })
                .await
                .unwrap();
            run.answer("First.");
            setup.next_run().await.answer("Kept.");
        } else {
            run.answer("Done.");
        }
        setup.outcome(schedule.id).await;
        // The run is recorded before the user's own turn ends.
        while setup.db.user_messages_in(chat).await.unwrap() < if minute == 0 { 2 } else { 1 } {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    let exists = |chat: Uuid| {
        let chats = setup.chats.clone();
        async move { chats.find_chat(chat).await.unwrap().is_some() }
    };
    assert!(exists(chats[0]).await, "the user wrote in it");
    assert!(!exists(chats[1]).await, "beyond the last two runs");
    assert!(exists(chats[2]).await);
    assert!(exists(chats[3]).await);
    let mut deleted = Vec::new();
    while let Ok(notice) = setup.notices.try_recv() {
        if let ScheduleEvent::ChatDeleted(chat) = notice {
            deleted.push(chat);
        }
    }
    assert_eq!(deleted, [chats[1]]);
    assert_eq!(setup.runs_of(schedule.id).await.len(), 4, "runs are kept");
}

#[tokio::test]
async fn a_scheduled_runs_chat_cannot_start_linked_chats() {
    let mut setup = setup(true).await;
    let schedule = setup.schedule("Alone", NINE).await;
    setup.scheduler.run_now(schedule.id).await.unwrap();
    let run = setup.next_run().await;
    assert!(setup.linked.starts_no_chats(run.chat()).await.unwrap());
    let refused = setup
        .linked
        .start_chat(
            run.chat(),
            StartLinkedChatInput {
                brief: "Help".into(),
                title: "Helper".into(),
                ..Default::default()
            },
        )
        .await;
    match refused {
        Err(LinkedChatError::Refused(reason)) => assert!(reason.contains("schedule"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    let asked = setup.linked.ask_chat(run.chat(), "Any", "Why?").await;
    match asked {
        Err(LinkedChatError::Refused(reason)) => assert!(reason.contains("schedule"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    run.answer("Done.");
    setup.outcome(schedule.id).await;
}

#[tokio::test]
async fn a_missing_folder_fails_the_run_without_a_chat() {
    let mut setup = setup(true).await;
    let mut schedule = setup.schedule("Lost", NINE).await;
    schedule.project_id = Some(Uuid::new_v4().to_string());
    let schedule = setup.scheduler.save(schedule).await.unwrap();
    setup.scheduler.run_now(schedule.id).await.unwrap();
    setup.no_run().await;
    let run = setup.outcome(schedule.id).await;
    assert_eq!(run.outcome, Some(RunOutcome::Failed));
    assert_eq!(run.chat_id, None);
    assert!(run.detail.unwrap().contains("project"));
    assert!(setup.chats.list_chats().await.unwrap().is_empty());
}

#[tokio::test]
async fn with_the_setting_off_or_nothing_enabled_no_timer_runs() {
    let setup = setup(false).await;
    let schedule = setup.schedule("Off", NINE).await;
    assert_eq!(setup.scheduler.tick().await, None, "setting off");
    assert!(setup.scheduler.run_now(schedule.id).await.is_err());

    let setup = self::setup(true).await;
    assert_eq!(setup.scheduler.tick().await, None, "no schedules");
    let schedule = setup.schedule("Paused", NINE).await;
    setup
        .scheduler
        .set_enabled(schedule.id, false)
        .await
        .unwrap();
    assert_eq!(setup.next_due(schedule.id).await, None);
    assert_eq!(setup.scheduler.tick().await, None, "none enabled");
}

#[tokio::test]
async fn the_timing_task_sleeps_in_steps_and_compares_wall_clock_time_after_sleep() {
    let mut setup = setup(true).await;
    let schedule = setup.schedule("Morning", NINE).await;
    setup.scheduler.start();
    let step = tokio::time::timeout(Duration::from_secs(5), setup.sleeps.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(step, Duration::from_secs(60), "one hour away, one step");
    // The Mac slept through most of the hour; the step ends just after the due time.
    setup.set_time(at(9, 9, 0, 40));
    setup.resume.send(()).unwrap();
    let run = setup.next_run().await;
    run.answer("Done.");
    setup.outcome(schedule.id).await;

    // With the setting off the task waits with no timer at all.
    let mut settings = setup.db.app_settings().await.unwrap();
    settings.scheduled_tasks_enabled = false;
    setup.db.save_app_settings(&settings).await.unwrap();
    setup.scheduler.wake();
    // Answer every look it still asks for, until it asks for none.
    let mut looks = 0;
    while let Ok(Some(step)) =
        tokio::time::timeout(Duration::from_millis(300), setup.sleeps.recv()).await
    {
        assert!(step <= Duration::from_secs(60));
        looks += 1;
        assert!(looks < 10, "the task should go quiet");
        setup.resume.send(()).unwrap();
    }
}
