#![cfg(unix)]

use smaller_talk_application::{
    CompactionOutcome, CompactionRequest, ExecutionAdapter, ExecutionEvent, ExecutionRequest,
    LinkedChatsEndpoint,
};
use smaller_talk_domain::{Activity, ExecutionBinding, ExecutionSettings, Provider};
use smaller_talk_infrastructure::{AgentRouter, ClaudeAdapter, CodexAdapter};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

/// A Codex app-server whose two MCP servers take 0.4 seconds to start. It logs what it does,
/// with its pid, to `log` beside it.
const SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, signal, sys, threading, time

lock = threading.Lock()
def send(value):
    with lock:
        print(json.dumps(value), flush=True)

root = pathlib.Path(__file__).parent
pid = os.getpid()
def log(line):
    with lock, (root / "log").open("a") as file:
        file.write(f"{pid} {line}\n")

servers = ["codex_apps", "node_repl"]
def status(thread, state):
    for name in servers:
        send({"method": "mcpServer/startupStatus/updated",
              "params": {"threadId": thread, "name": name, "status": state}})
def connect(thread):
    def ready():
        time.sleep(0.4)
        log("connectors ready")
        status(thread, "ready")
    threading.Thread(target=ready, daemon=True).start()

def stopped(*_):
    # Codex stops the commands it started, then exits.
    log("term")
    sys.exit(0)
signal.signal(signal.SIGTERM, stopped)

def command(thread, turn, item, state):
    send({"method": f"item/{state}", "params": {"threadId": thread, "turnId": turn,
          "item": {"type": "commandExecution", "id": item, "status": "inProgress"}}})

def finish_when_asked(thread, turn):
    # The test creates `finish-command` to let the command end.
    while not (root / "finish-command").exists():
        time.sleep(0.02)
    command(thread, turn, "server", "completed")
    log("command finished")

log("start")
thread = None
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if method == "initialize":
        send({"id": request["id"], "result": {}})
    elif method == "thread/resume":
        thread = request["params"]["threadId"]
        # A resumed thread reports its servers before it answers.
        status(thread, "starting")
        connect(thread)
        log("resume " + thread)
        send({"id": request["id"], "result": {"thread": {"id": thread}}})
    elif method == "thread/start":
        thread = f"thread-{pid}"
        log("new " + thread)
        send({"id": request["id"], "result": {"thread": {"id": thread}}})
        # A new one, just after.
        status(thread, "starting")
        connect(thread)
    elif method == "turn/start":
        log(f"turn {request['id']} {request['params']['threadId']}")
        turn = f"turn-{request['id']}"
        prompt = json.dumps(request["params"]["input"])
        send({"id": request["id"], "result": {"turn": {"id": turn}}})
        send({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn}}})
        if "slow" in prompt:
            # A command that runs until the turn is stopped.
            command(thread, turn, "tests", "started")
            log("running")
            continue
        if "background" in prompt:
            # A command left running after the turn, such as a dev server.
            command(thread, turn, "server", "started")
            threading.Thread(target=finish_when_asked, args=(thread, turn), daemon=True).start()
        send({"method": "item/agentMessage/delta",
              "params": {"threadId": thread, "turnId": turn, "delta": f"pid={pid}"}})
        send({"method": "turn/completed",
              "params": {"threadId": thread, "turn": {"id": turn, "status": "completed"}}})
        if "exit now" in prompt:
            break
        # Codex reports going idle after the turn ends, while the process is parked.
        send({"method": "thread/status/changed",
              "params": {"threadId": thread, "status": {"type": "idle"}}})
    elif method == "thread/compact/start":
        log("compact " + request["params"]["threadId"])
        send({"id": request["id"], "result": {}})
        send({"method": "item/completed",
              "params": {"threadId": thread, "item": {"type": "contextCompaction"}}})
        send({"method": "turn/completed",
              "params": {"threadId": thread, "turn": {"id": "compaction", "status": "completed"}}})
log("exit")
"#;

struct Fixture {
    folder: tempfile::TempDir,
    router: Arc<AgentRouter>,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let executable = folder.path().join("codex-fixture");
        fs::write(&executable, SCRIPT).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let router = AgentRouter::new(CodexAdapter::new(&executable), ClaudeAdapter::new("unused"));
        Self { folder, router }
    }

    fn root(&self) -> &Path {
        self.folder.path()
    }

    fn request(&self) -> ExecutionRequest {
        ExecutionRequest {
            continuation: false,
            chat_id: Uuid::new_v4(),
            workspace: self.root().into(),
            binding: None,
            prompt: "test turn".into(),
            settings: ExecutionSettings {
                provider: Provider::Codex,
                model: Some("fixture-model".into()),
                effort: Some("low".into()),
                ..Default::default()
            },
            instructions: Default::default(),
            attachments: Vec::new(),
            skills: Vec::new(),
            retry_inputs: Vec::new(),
            prior_context: None,
            linked_chats: None,
        }
    }

    /// What the fixture processes did, in order, each line led by the process's pid.
    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.root().join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn starts(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter_map(|line| line.strip_suffix(" start").map(str::to_owned))
            .collect()
    }

    async fn turn(&self, request: ExecutionRequest) -> (ExecutionBinding, String, Vec<Activity>) {
        let (events, mut stream) = mpsc::unbounded_channel();
        self.router.execute(request, events).await.unwrap();
        let mut binding = None;
        let mut answer = String::new();
        let mut activity = Vec::new();
        while let Ok(event) = stream.try_recv() {
            match event {
                ExecutionEvent::BindingEstablished(value) => binding = Some(value),
                ExecutionEvent::TextDelta(text) => answer.push_str(&text),
                ExecutionEvent::Activity(value) => activity.push(value),
                _ => {}
            }
        }
        (binding.unwrap(), answer, activity)
    }
}

/// Wait for a line the fixture writes once a process has done something.
async fn logged(fixture: &Fixture, line: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !fixture.log().iter().any(|logged| logged == line) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {line:?} in {:?}", fixture.log()));
}

async fn logged_suffix(fixture: &Fixture, suffix: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !fixture.log().iter().any(|logged| logged.ends_with(suffix)) {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected a line ending {suffix:?} in {:?}", fixture.log()));
}

fn position(log: &[String], line: &str) -> usize {
    log.iter()
        .position(|logged| logged == line)
        .unwrap_or_else(|| panic!("expected {line:?} in {log:?}"))
}

#[tokio::test]
async fn a_new_process_waits_for_connectors_then_the_next_turn_reuses_it() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, first, activity) = fixture.turn(request.clone()).await;
    let pid = &fixture.starts()[0];
    assert_eq!(first, format!("pid={pid}"));
    assert_eq!(activity.first(), Some(&Activity::Connecting));
    // Codex lists connector skills only once its connectors are ready.
    let log = fixture.log();
    assert!(
        position(&log, &format!("{pid} connectors ready"))
            < position(&log, &format!("{pid} turn 3 thread-{pid}"))
    );

    // Turn settings travel with each turn, so a new effort keeps the process.
    request.binding = Some(binding);
    request.settings.effort = Some("high".into());
    let (_, second, activity) = fixture.turn(request.clone()).await;
    assert_eq!(second, first);
    assert!(!activity.contains(&Activity::Connecting));
    assert_eq!(fixture.starts().len(), 1);
    // A reused process neither reopens the thread nor reuses the last turn's request ids.
    assert_eq!(
        fixture.log().last().unwrap(),
        &format!("{pid} turn 6 thread-{pid}")
    );

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    logged(&fixture, &format!("{pid} exit")).await;
    let (_, third, activity) = fixture.turn(request).await;
    assert_ne!(third, first);
    assert_eq!(activity.first(), Some(&Activity::Connecting));
    let next = &fixture.starts()[1];
    let log = fixture.log();
    assert!(position(&log, &format!("{next} resume thread-{pid}")) > 0);
    assert!(
        position(&log, &format!("{next} connectors ready"))
            < position(&log, &format!("{next} turn 3 thread-{pid}"))
    );
}

#[tokio::test]
async fn new_instructions_or_a_new_linked_chat_token_start_a_new_process() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, _, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);

    request.instructions.text = "new instructions".into();
    fixture.turn(request.clone()).await;
    request.linked_chats = Some(LinkedChatsEndpoint {
        url: "http://127.0.0.1:9/mcp".into(),
        token: "first-token".into(),
    });
    fixture.turn(request.clone()).await;
    fixture.turn(request.clone()).await;
    request.linked_chats = Some(LinkedChatsEndpoint {
        url: "http://127.0.0.1:9/mcp".into(),
        token: "second-token".into(),
    });
    fixture.turn(request).await;

    let starts = fixture.starts();
    assert_eq!(starts.len(), 4);
    // Each replaced process is closed before the next one opens the thread.
    let log = fixture.log();
    for pair in starts.windows(2) {
        assert!(
            position(&log, &format!("{} exit", pair[0]))
                < position(&log, &format!("{} start", pair[1]))
        );
    }
}

#[tokio::test]
async fn compaction_closes_the_warm_process_before_opening_its_thread() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, _, _) = fixture.turn(request.clone()).await;
    let outcome = fixture
        .router
        .compact(CompactionRequest {
            chat_id: request.chat_id,
            binding: binding.clone(),
            workspace: request.workspace.clone(),
            settings: request.settings.clone(),
            instructions: request.instructions.clone(),
        })
        .await
        .unwrap();
    assert_eq!(outcome, CompactionOutcome::Compacted);
    let starts = fixture.starts();
    let log = fixture.log();
    let thread = &binding.native_session_id;
    assert!(
        position(&log, &format!("{} exit", starts[0]))
            < position(&log, &format!("{} compact {thread}", starts[1]))
    );

    // The next turn reads the compacted thread from a new process.
    request.binding = Some(binding);
    fixture.turn(request).await;
    assert_eq!(fixture.starts().len(), 3);
}

#[tokio::test]
async fn an_exited_server_is_reaped_without_another_turn() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    request.prompt = "exit now".into();
    fixture.turn(request).await;
    let pid = &fixture.starts()[0];
    logged(&fixture, &format!("{pid} exit")).await;
    let pid = rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while rustix::process::test_kill_process(pid).is_ok() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the parked child should be reaped");
}

#[tokio::test]
async fn another_chat_takes_the_warm_slot() {
    let fixture = Fixture::new();
    let first = fixture.request();
    fixture.turn(first.clone()).await;
    fixture.turn(fixture.request()).await;
    let starts = fixture.starts();
    assert_eq!(starts.len(), 2);
    logged(&fixture, &format!("{} exit", starts[0])).await;
    assert!(!fixture.log().contains(&format!("{} exit", starts[1])));
}

#[tokio::test]
async fn stopping_a_turn_closes_codex_so_it_stops_its_command() {
    let fixture = Arc::new(Fixture::new());
    let mut request = fixture.request();
    request.prompt = "slow".into();
    let running = fixture.clone();
    let turn = tokio::spawn(async move {
        let (events, _stream) = mpsc::unbounded_channel();
        running.router.execute(request, events).await
    });
    logged_suffix(&fixture, " running").await;
    let pid = fixture.starts()[0].clone();
    // What Stop does.
    turn.abort();
    assert!(turn.await.unwrap_err().is_cancelled());
    // Killed outright, the fixture could not log its exit, and Codex its command's end.
    logged(&fixture, &format!("{pid} exit")).await;
}

#[tokio::test]
async fn a_command_left_running_keeps_its_process_until_it_ends() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    request.prompt = "background".into();
    fixture.turn(request).await;
    let pid = fixture.starts()[0].clone();

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    // Another chat's turn takes the warm slot only from an idle process.
    fixture.turn(fixture.request()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!fixture.log().contains(&format!("{pid} exit")));

    fs::write(fixture.root().join("finish-command"), "").unwrap();
    logged(&fixture, &format!("{pid} command finished")).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    logged(&fixture, &format!("{pid} exit")).await;
}

#[tokio::test]
async fn quitting_asks_codex_processes_to_stop() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    request.prompt = "background".into();
    fixture.turn(request).await;
    let pid = fixture.starts()[0].clone();
    fixture.router.stop_agent_processes();
    logged(&fixture, &format!("{pid} term")).await;
}
