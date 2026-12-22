//! The local extension path against a real database and a standalone fixture process.
//! No provider is involved: a counting executor proves the extension never starts a turn.

use async_trait::async_trait;
use smaller_talk_application::*;
use smaller_talk_database::{
    SqliteChatStore, create_empty_database, migrate_existing, open_existing,
};
use smaller_talk_domain::*;
use smaller_talk_infrastructure::{Backoff, ExtensionConfig, ExtensionSupervisor};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
use uuid::Uuid;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/chat_extension.py"
);
const FAST: Backoff = Backoff {
    first: Duration::from_millis(50),
    longest: Duration::from_millis(100),
    steady: Duration::from_secs(5),
};

#[derive(Default)]
struct CountingExecutor(AtomicUsize, std::sync::Mutex<Vec<String>>);

#[async_trait]
impl ExecutionAdapter for CountingExecutor {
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
        req: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        self.1.lock().unwrap().push(req.full_prompt());
        let _ = events.send(ExecutionEvent::TextDelta("Answer".into()));
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    database: PathBuf,
    state: PathBuf,
    chat: Uuid,
    executor: Arc<CountingExecutor>,
    conversation: ConversationService,
}

struct Running {
    service: Arc<ExtensionService>,
    events: mpsc::UnboundedReceiver<ExtensionEvent>,
    supervisor: ExtensionSupervisor,
}

async fn store(path: &Path) -> Arc<SqliteChatStore> {
    Arc::new(SqliteChatStore::new(open_existing(path).await.unwrap()))
}

impl Harness {
    async fn new(script: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("chats.sqlite3");
        create_empty_database(&database).await.unwrap();
        migrate_existing(&database).await.unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(state.join("script.jsonl"), script.join("\n") + "\n").unwrap();
        let store = store(&database).await;
        let executor = Arc::new(CountingExecutor::default());
        let conversation = ConversationService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            executor.clone(),
            dir.path().to_path_buf(),
        );
        let chat = ChatService::new(store.clone(), store)
            .create_empty_chat()
            .await
            .unwrap()
            .id;
        Self {
            _dir: dir,
            database,
            state,
            chat,
            executor,
            conversation,
        }
    }

    /// Open the database again, as a relaunch does, and start the extension.
    async fn launch(&self) -> Running {
        let (events_out, events) = mpsc::unbounded_channel();
        let service = Arc::new(ExtensionService::new(
            store(&self.database).await,
            ExtensionBinding {
                id: "fixture".into(),
                chat: self.chat,
            },
            events_out,
        ));
        let config = ExtensionConfig {
            panel: None,
            share_thread_history: false,
            id: "fixture".into(),
            chat: self.chat,
            command: FIXTURE.into(),
            args: vec![self.state.display().to_string()],
        };
        let supervisor = ExtensionSupervisor::start(
            &tokio::runtime::Handle::current(),
            config,
            service.clone(),
            FAST,
        );
        Running {
            service,
            events,
            supervisor,
        }
    }

    fn received(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.state.join("received.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn inject(&self, line: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state.join("inject.jsonl"))
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(self.state.join("starts"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// The extension caused no turn: nothing ran and no message was saved.
    async fn assert_no_model_turn(&self) {
        assert_eq!(self.executor.0.load(Ordering::SeqCst), 0);
        assert!(
            self.conversation
                .list_messages(self.chat)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

async fn eventually<F: std::future::Future<Output = bool>>(
    what: &str,
    mut check: impl FnMut() -> F,
) {
    for _ in 0..300 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn state_of(service: &ExtensionService, id: &str) -> Option<RequestState> {
    service
        .requests(50)
        .await
        .unwrap()
        .iter()
        .find(|request| request.id == id)
        .map(ExtensionRequest::state)
}

const Q1: &str = r#"{"type":"request","id":"q1","kind":"question","author":"Ann","text":"First?"}"#;
const Q2: &str =
    r#"{"type":"request","id":"q2","kind":"question","author":"Ann","text":"Second?"}"#;
const E1: &str = r#"{"type":"request","id":"e1","kind":"event","author":"Ann","text":"FYI"}"#;

#[tokio::test]
async fn delivery_targeted_reply_restart_and_acknowledgment() {
    let harness = Harness::new(&[E1, Q1, Q2]).await;
    std::fs::write(harness.state.join("hold_ack"), "").unwrap();
    let first = harness.launch().await;
    eventually("three requests", || async {
        first.service.requests(50).await.unwrap().len() == 3
    })
    .await;
    assert_eq!(
        state_of(&first.service, "e1").await,
        Some(RequestState::Event)
    );

    // A reply goes only to the question it names, and nothing is resolved without an ack.
    first.service.answer("q2", "two").await.unwrap();
    eventually("answer delivered", || async {
        harness.received().len() == 2
    })
    .await;
    let received = harness.received();
    assert_eq!(received[0]["type"], "hello");
    assert_eq!(received[1]["id"], "q2");
    assert_eq!(received[1]["text"], "two");
    assert_eq!(
        state_of(&first.service, "q2").await,
        Some(RequestState::Answered)
    );
    assert_eq!(
        state_of(&first.service, "q1").await,
        Some(RequestState::Open)
    );
    // The unaddressed question and the event cannot be answered, and a second reply is refused.
    assert!(first.service.answer("e1", "no").await.is_err());
    assert!(first.service.answer("q2", "again").await.is_err());
    assert!(first.service.answer("nope", "x").await.is_err());

    // Quit with the answer pending, then relaunch against the same database.
    first.supervisor.stop().await;
    std::fs::remove_file(harness.state.join("hold_ack")).unwrap();
    let second = harness.launch().await;
    eventually("q2 resolved", || async {
        state_of(&second.service, "q2").await == Some(RequestState::Resolved)
    })
    .await;
    // The fixture sent all three again; nothing was stored twice and q1 is still open.
    eventually("two starts", || async { harness.starts() == 2 }).await;
    assert_eq!(second.service.requests(50).await.unwrap().len(), 3);
    assert_eq!(
        state_of(&second.service, "q1").await,
        Some(RequestState::Open)
    );
    assert!(
        harness
            .received()
            .iter()
            .all(|line| line["type"] == "hello" || line["id"] == "q2")
    );
    // A redelivered, already resolved question is not asked or answered again.
    let answers = harness.received().len();
    harness.inject(Q2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(harness.received().len(), answers);

    second.supervisor.stop().await;
    harness.assert_no_model_turn().await;
}

#[tokio::test]
async fn bad_input_is_bounded_and_cannot_choose_a_destination() {
    let harness = Harness::new(&[]).await;
    let running = harness.launch().await;
    eventually("connected", || async { harness.starts() == 1 }).await;
    let elsewhere = Uuid::new_v4();
    harness.inject(&format!(
        r#"{{"type":"request","id":"x","kind":"event","author":"Ann","text":"hi","chat":"{elsewhere}","extension":"other"}}"#
    ));
    harness.inject(&format!(
        r#"{{"type":"request","id":"big","kind":"event","author":"Ann","text":"{}"}}"#,
        "a".repeat(MAX_TEXT_BYTES + 1)
    ));
    harness.inject("{not json");
    harness.inject(r#"{"type":"ack","id":"unknown"}"#);
    eventually("event stored", || async {
        state_of(&running.service, "x").await == Some(RequestState::Event)
    })
    .await;
    let stored = running.service.requests(50).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        (stored[0].chat, stored[0].extension.as_str()),
        (harness.chat, "fixture")
    );

    // What the child is given: nothing from this app's environment, and its own folder.
    let env: serde_json::Value =
        serde_json::from_slice(&std::fs::read(harness.state.join("env.json")).unwrap()).unwrap();
    // (Apple's python shim adds a few SDK variables of its own, so check what must be absent.)
    let names: Vec<_> = env["env"].as_object().unwrap().keys().cloned().collect();
    assert!(names.contains(&"PATH".to_owned()));
    assert!(std::env::var_os("HOME").is_some());
    assert!(
        !names
            .iter()
            .any(|name| name == "HOME" || name == "USER" || name.starts_with("SMALLER_TALK"))
    );
    assert_eq!(
        Path::new(env["cwd"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        Path::new(FIXTURE).parent().unwrap().canonicalize().unwrap()
    );

    // Persistent junk ends the extension for the session; it is not restarted in a loop.
    for _ in 0..25 {
        harness.inject("junk");
    }
    let mut running = running;
    loop {
        match running.events.recv().await.unwrap() {
            ExtensionEvent::Connection(ExtensionConnection::Stopped(why)) => {
                assert!(why.contains("invalid"), "{why}");
                break;
            }
            _ => continue,
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(harness.starts(), 1);
    running.supervisor.stop().await;
    harness.assert_no_model_turn().await;
}

#[tokio::test]
async fn a_child_that_exits_is_started_again_and_answers_wait_for_it() {
    let harness = Harness::new(&[Q1]).await;
    let running = harness.launch().await;
    eventually("q1", || async {
        state_of(&running.service, "q1").await == Some(RequestState::Open)
    })
    .await;
    std::fs::write(harness.state.join("hold_ack"), "").unwrap();
    std::fs::write(harness.state.join("exit_now"), "").unwrap();
    eventually("restart", || async { harness.starts() == 2 }).await;
    // The restarted child asked again: still one request.
    assert_eq!(running.service.requests(50).await.unwrap().len(), 1);
    // Answered while connected and held: it stays answered, not resolved.
    running.service.answer("q1", "yes").await.unwrap();
    eventually("delivered", || async {
        harness.received().iter().any(|line| line["id"] == "q1")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        state_of(&running.service, "q1").await,
        Some(RequestState::Answered)
    );
    running.supervisor.stop().await;
    harness.assert_no_model_turn().await;
}

#[tokio::test]
async fn a_reporting_supervisor_keeps_why_the_program_exited() {
    let harness = Harness::new(&[]).await;
    let (events, _events) = mpsc::unbounded_channel();
    let service = Arc::new(ExtensionService::new(
        store(&harness.database).await,
        ExtensionBinding {
            id: "fixture".into(),
            chat: harness.chat,
        },
        events,
    ));
    let config = ExtensionConfig {
        panel: None,
        share_thread_history: false,
        id: "fixture".into(),
        chat: harness.chat,
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "echo noise >&2; echo why >&2; exit 2".into()],
    };
    let failure = smaller_talk_infrastructure::Failure::default();
    let supervisor = ExtensionSupervisor::start_reporting(
        &tokio::runtime::Handle::current(),
        config,
        service,
        FAST,
        failure.clone(),
    );
    eventually("the reason", || async {
        failure.lock().unwrap().as_deref() == Some("why")
    })
    .await;
    supervisor.stop().await;
}

#[test]
fn configuration_is_explicit_and_strict() {
    let chat = Uuid::new_v4();
    let good = format!(r#"{{"id":"demo-1","chat":"{chat}","command":"/bin/echo","args":["a"]}}"#);
    let config = ExtensionConfig::parse(&good).unwrap();
    assert!(!config.share_thread_history);
    let paired = format!(
        r#"{{"id":"d","chat":"{chat}","command":"/bin/echo","panel":"fixture","share_thread_history":true}}"#
    );
    assert!(
        ExtensionConfig::parse(&paired)
            .unwrap()
            .share_thread_history
    );
    assert_eq!((config.chat, config.args), (chat, vec!["a".to_owned()]));
    for bad in [
        format!(r#"{{"id":"d","chat":"{chat}","command":"relative"}}"#),
        format!(r#"{{"id":"bad id","chat":"{chat}","command":"/bin/echo"}}"#),
        r#"{"id":"d","chat":"nope","command":"/bin/echo"}"#.to_owned(),
        format!(r#"{{"id":"d","chat":"{chat}","command":"/bin/echo","shell":"x"}}"#),
        format!(r#"{{"id":"d","chat":"{chat}","command":"/bin/echo","args":[1]}}"#),
    ] {
        assert!(ExtensionConfig::parse(&bad).is_err(), "{bad}");
    }
    assert_eq!(
        ExtensionConfig::load(Path::new("/nonexistent/chat-extension.json")),
        Ok(None)
    );
}

#[tokio::test]
async fn requests_are_scoped_to_extension_and_chat_and_pending_questions_stay_reachable() {
    let harness = Harness::new(&[E1]).await;
    let store = store(&harness.database).await;
    let other_chat = ChatService::new(store.clone(), store.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let (events, _seen) = mpsc::unbounded_channel();
    let service = |id: &str, chat| {
        ExtensionService::new(
            store.clone(),
            ExtensionBinding {
                id: id.into(),
                chat,
            },
            events.clone(),
        )
    };
    let question = |id: &str| IncomingRequest::new(id, RequestKind::Question, "Ann", "Which?");
    // The same id under another chat, and under another extension, is another request.
    let mine = service("one", harness.chat);
    let moved = service("one", other_chat);
    let other = service("two", harness.chat);
    for s in [&mine, &moved, &other] {
        assert_eq!(
            s.receive(question("q").unwrap()).await.unwrap(),
            Received::Stored
        );
    }
    mine.answer("q", "mine").await.unwrap();
    assert_eq!(
        state_of(&moved, "q").await,
        Some(RequestState::Open),
        "another chat's question is untouched"
    );
    assert_eq!(state_of(&other, "q").await, Some(RequestState::Open));
    assert!(moved.answer("q", "late").await.is_ok());
    assert_eq!(
        moved.acknowledge("zzz").await.unwrap(),
        ResolveOutcome::Unknown
    );
    // An acknowledgment from another binding resolves nothing here.
    assert_eq!(
        other.acknowledge("q").await.unwrap(),
        ResolveOutcome::NotAnswered
    );
    assert_eq!(state_of(&mine, "q").await, Some(RequestState::Answered));
    let (link, mut outbound) = mpsc::unbounded_channel();
    mine.connected(link).await.unwrap();
    assert_eq!(outbound.recv().await.unwrap().text, "mine");
    assert!(outbound.try_recv().is_err());

    // A pending question stays shown even after more than the shown count of newer events.
    mine.receive(question("old").unwrap()).await.unwrap();
    for n in 0..60 {
        let event = IncomingRequest::new(&format!("e{n}"), RequestKind::Event, "Ann", "fyi");
        mine.receive(event.unwrap()).await.unwrap();
    }
    let shown = mine.requests(50).await.unwrap();
    assert!(shown.iter().any(|r| r.id == "old"));
    assert!(shown.iter().any(|r| r.id == "q"));
    assert_eq!(shown.len(), 52);
    assert!(
        shown
            .iter()
            .all(|r| r.chat == harness.chat && r.extension == "one")
    );
}

#[tokio::test]
async fn paired_threads_reuse_their_own_empty_chat_and_keep_the_transport_binding() {
    let h = Harness::new(&[]).await;
    let db = store(&h.database).await;
    let project = Project {
        id: Uuid::new_v4(),
        name: "Tests".into(),
        folder: None,
    };
    db.save_project(&project).await.unwrap();
    let prefs = ChatPreferences {
        project_id: Some(project.id.to_string()),
        ..Default::default()
    };
    db.save_preferences(h.chat, &prefs).await.unwrap();
    let binding = ExtensionBinding {
        id: "fixture".into(),
        chat: h.chat,
    };
    let service =
        || ExtensionService::new(db.clone(), binding.clone(), mpsc::unbounded_channel().0);
    let request = |id: &str, key: &str, destination: Option<Uuid>| {
        let mut q = IncomingRequest::new(id, RequestKind::Question, "Operator", "Which?").unwrap();
        q.thread = Some(ExtensionThread {
            key: key.into(),
            destination,
            title: "Test conversation".into(),
        });
        q
    };
    let first = request("q1", "a", None);
    assert!(service().receive(first.clone()).await.is_err());
    let paired = || service().paired_with(Some("fixture".into()));
    assert_eq!(
        paired().receive(first.clone()).await.unwrap(),
        Received::Stored
    );
    let target = paired().requests(50).await.unwrap()[0].chat;
    assert_ne!(target, h.chat);
    assert_eq!(db.preferences(target).await.unwrap(), prefs);
    assert_eq!(
        db.find_chat(target).await.unwrap().unwrap().title,
        "Test conversation"
    );
    assert_eq!(
        paired().receive(first).await.unwrap(),
        Received::Redelivered
    );
    paired().receive(request("q2", "a", None)).await.unwrap();
    paired()
        .receive(request("q3", "b", Some(h.chat)))
        .await
        .unwrap();
    assert!(
        paired()
            .receive(request("q4", "a", Some(h.chat)))
            .await
            .is_err()
    );
    assert!(paired().receive(request("q5", "b", None)).await.is_err());
    let outside = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap();
    assert!(
        paired()
            .receive(request("q6", "c", Some(outside.id)))
            .await
            .is_err()
    );
    assert!(
        paired()
            .receive(request("q1", "b", Some(h.chat)))
            .await
            .is_err()
    );
    let items = paired().requests(50).await.unwrap();
    assert_eq!(
        items.iter().map(|q| q.chat).collect::<Vec<_>>(),
        [target, target, h.chat]
    );
    paired().answer("q2", "yes").await.unwrap();
    assert!(paired().thread_context(target).await.unwrap().is_none());
    let shared = Arc::new(paired().share_thread_history(true));
    assert!(shared.thread_context(h.chat).await.unwrap().is_none());
    let mut reused = request("other", "extra", Some(target));
    reused.text = "Which region?".into();
    paired().receive(reused).await.unwrap();
    let mut unrelated = request("unrelated", "elsewhere", None);
    unrelated.text = "Private in another chat".into();
    paired().receive(unrelated).await.unwrap();
    let existing = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    db.save_preferences(existing, &prefs).await.unwrap();
    paired()
        .receive(request("manual", "ordinary", Some(existing)))
        .await
        .unwrap();
    assert!(shared.thread_context(existing).await.unwrap().is_none());
    let conversation = h.conversation.with_extension(Some(shared));
    let ask = || {
        conversation.send_message(
            SendMessageInput {
                chat_id: target,
                prompt: "What is pending?".into(),
            },
            mpsc::unbounded_channel().0,
        )
    };
    ask().await.unwrap();
    let question = h.executor.1.lock().unwrap()[0].clone();
    assert_eq!(question.matches("Which?").count(), 2);
    assert!(question.contains("yes") && question.ends_with("What is pending?"));
    assert!(question.contains("Which region?") && !question.contains("Private in another chat"));
    let mut event = request("finished", "extra", Some(target));
    event.kind = RequestKind::Event;
    event.text = "All finished".into();
    paired().receive(event).await.unwrap();
    ask().await.unwrap();
    let completion = h.executor.1.lock().unwrap()[1].clone();
    let latest = completion
        .lines()
        .find(|line| line.starts_with("Latest extension message"))
        .unwrap();
    assert!(latest.contains("All finished") && latest.contains("extra"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    paired().connected(tx).await.unwrap();
    assert_eq!(rx.try_recv().unwrap().id, "q2");
    paired().acknowledge("q2").await.unwrap();
    assert_eq!(
        paired().requests(50).await.unwrap()[1].state(),
        RequestState::Resolved
    );
    assert_eq!(h.executor.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn reference_reaches_project_chats_without_sharing_thread_history() {
    let h = Harness::new(&[]).await;
    let db = store(&h.database).await;
    let project = Project {
        id: Uuid::new_v4(),
        name: "Example".into(),
        folder: Some(h._dir.path().to_owned()),
    };
    db.save_project(&project).await.unwrap();
    let prefs = ChatPreferences {
        project_id: Some(project.id.to_string()),
        ..Default::default()
    };
    db.save_preferences(h.chat, &prefs).await.unwrap();
    let service = Arc::new(
        ExtensionService::new(
            db.clone(),
            ExtensionBinding {
                id: "fixture".into(),
                chat: h.chat,
            },
            mpsc::unbounded_channel().0,
        )
        .paired_with(Some("panel".into())),
    );
    let mut event =
        IncomingRequest::new("event", RequestKind::Event, "Worker", "Private progress").unwrap();
    event.thread = Some(ExtensionThread {
        key: "demo".into(),
        destination: None,
        title: "Run".into(),
    });
    service.receive(event).await.unwrap();
    let target = service.requests(1).await.unwrap()[0].chat;
    let outside = ChatService::new(db.clone(), db.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let conversation = h
        .conversation
        .with_workspace(db.clone(), db.clone())
        .with_extension(Some(service))
        .with_extension_reference(Some((project.id.to_string(), "Authoring guide".into())));
    for chat_id in [h.chat, target, target, outside] {
        conversation
            .send_message(
                SendMessageInput {
                    chat_id,
                    prompt: "How do I get started?".into(),
                },
                mpsc::unbounded_channel().0,
            )
            .await
            .unwrap();
    }
    let prompts = h.executor.1.lock().unwrap();
    for prompt in &prompts[..3] {
        assert_eq!(prompt.matches("Authoring guide").count(), 1);
        assert!(!prompt.contains("Private progress"));
        assert!(prompt.ends_with("How do I get started?"));
    }
    assert!(!prompts[3].contains("Authoring guide"));
}
