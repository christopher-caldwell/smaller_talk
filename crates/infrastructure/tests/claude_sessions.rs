#![cfg(unix)]

use smaller_talk_application::{
    CompactionOutcome, CompactionRequest, DiagnosticEvent, DiagnosticLog, ExecutionAdapter,
    ExecutionEvent, ExecutionRequest, LinkedChatsEndpoint, ProviderControl, install_diagnostic_log,
};
use smaller_talk_domain::{Activity, Attachment, ExecutionBinding, ExecutionSettings, Provider};
use smaller_talk_infrastructure::{AgentRouter, ClaudeAdapter, CodexAdapter};
use std::{
    fs, os::unix::fs::PermissionsExt, path::Path, process::Stdio, sync::Arc, time::Duration,
};
use tokio::{process::Command, sync::mpsc};
use uuid::Uuid;

const SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, signal, sys, threading, time

lock = threading.Lock()
def send(value):
    with lock:
        print(json.dumps(value), flush=True)

root = pathlib.Path(__file__).parent
pid = os.getpid()

def stopped(*_):
    # Claude stops the background commands it started, then exits.
    (root / f"term-{pid}").write_text("")
    sys.exit(0)
signal.signal(signal.SIGTERM, stopped)
args = sys.argv[1:]
is_probe = "--model" not in args
with (root / "starts").open("a") as log:
    log.write(f"{pid}\n")
with (root / "waits").open("a") as log:
    kind = "probe" if is_probe else ("resume" if "--resume" in args else "new")
    log.write(f"{kind} {os.environ.get('MCP_CONNECTION_NONBLOCKING', '-')}\n")
with (root / "tokens").open("a") as log:
    token = os.environ.get("SMALLER_TALK_CHATS_TOKEN", "-")
    log.write(f"{token} {' '.join(args).count(token) if token != '-' else 0}\n")

if "--resume" in args:
    session = args[args.index("--resume") + 1]
    state = root / session
    previous = int(state.read_text())
    try:
        os.kill(previous, 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError("The previous process still owns this session")
else:
    session = f"fixture-{pid}"
(root / session).write_text(str(pid))
turns = 0
for line in sys.stdin:
    frame = json.loads(line)
    if frame["type"] == "control_request":
        catalog = "Discovery process" if is_probe else "Turn process"
        send({"type":"control_response","response":{"request_id":frame["request_id"],"subtype":"success","response":{
          "models":[{"value":"fixture-model","displayName":catalog,"supportedEffortLevels":["low","high"]}]}}})
        continue
    prompt = frame["message"]["content"]
    text = prompt[0]["text"] if isinstance(prompt, list) else prompt
    if text == "/compact":
        send({"type":"system","subtype":"compact_boundary"})
        send({"type":"result","result":"compacted","is_error":False})
        continue
    send({"type":"user","uuid":frame["uuid"],"session_id":session})
    if text == "crash":
        sys.exit(1)
    if text == "slow":
        # A command that runs until the turn is stopped.
        (root / f"running-{pid}").write_text("")
        continue
    turns += 1
    if text in ("background", "background-twice"):
        # A background command outlives the turn; when it ends, Claude starts a turn itself.
        tasks = [{"task_id":"b1","task_type":"local_bash"}]
        if text == "background-twice":
            tasks.append({"task_id":"b2","task_type":"local_bash"})
        send({"type":"system","subtype":"background_tasks_changed","session_id":session,"tasks":tasks})
        send({"type":"assistant","session_id":session,"message":{"id":f"started-{turns}","content":[{"type":"text","text":"started"}]}})
        send({"type":"result","session_id":session,"result":"started","is_error":False})
        def finish(release=root / f"release-{pid}"):
            while not release.exists():
                time.sleep(0.01)
            for task in tasks:
                send({"type":"system","subtype":"task_notification","session_id":session,"task_id":task["task_id"],"status":"completed"})
            send({"type":"system","subtype":"background_tasks_changed","session_id":session,"tasks":[]})
            for _ in tasks[1:]:
                # As captured: ends queued together get a turn each, and one says nothing.
                send({"type":"system","subtype":"init","session_id":session})
                send({"type":"result","subtype":"success","session_id":session,"result":"","num_turns":0,"is_error":False,"origin":{"kind":"task-notification"}})
            send({"type":"system","subtype":"init","session_id":session})
            send({"type":"assistant","session_id":session,"message":{"id":"follow-up","content":[{"type":"text","text":"finished in background"}]}})
            send({"type":"result","session_id":session,"result":"finished in background","is_error":False,"origin":{"kind":"task-notification"}})
        threading.Thread(target=finish, daemon=True).start()
        continue
    answer = f"pid={pid},connector={'ready' if turns > 1 else 'connecting'}"
    usage = {"input_tokens":2,"cache_creation_input_tokens":100 * turns,"cache_read_input_tokens":1000}
    send({"type":"assistant","session_id":session,"message":{"id":"visible","content":[{"type":"text","text":answer}],"usage":usage}})
    send({"type":"result","session_id":session,"result":answer,"is_error":False,"total_cost_usd":0.01})
"#;

struct Fixture {
    folder: tempfile::TempDir,
    router: Arc<AgentRouter>,
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let executable = folder.path().join("claude-fixture");
        fs::write(&executable, SCRIPT).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let router = AgentRouter::new(CodexAdapter::new("unused"), ClaudeAdapter::new(&executable));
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
                provider: Provider::Claude,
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

    fn processes(&self) -> Vec<u32> {
        fs::read_to_string(self.root().join("starts"))
            .unwrap()
            .lines()
            .map(|line| line.parse().unwrap())
            .collect()
    }

    /// The linked-chat token each turn process received, or "-", and how often it was in argv.
    fn tokens(&self) -> Vec<String> {
        fs::read_to_string(self.root().join("tokens"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Each process start, as "probe", "new" or "resume", and the MCP wait it was given.
    fn waits(&self) -> Vec<String> {
        fs::read_to_string(self.root().join("waits"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    async fn turn(&self, request: ExecutionRequest) -> (ExecutionBinding, String) {
        let (binding, answer, _) = self.turn_with_activity(request).await;
        (binding, answer)
    }

    async fn turn_with_activity(
        &self,
        request: ExecutionRequest,
    ) -> (ExecutionBinding, String, Vec<Activity>) {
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

async fn assert_exited(pid: u32) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let status = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .await
                .unwrap();
            if !status.success() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the idle Claude child should exit");
}

#[tokio::test]
async fn reuses_connection_then_expires_and_starts_only_one_process_after_five_minutes() {
    let fixture = Fixture::new();
    let router = &fixture.router;
    assert_eq!(
        router.capabilities(Provider::Claude).await.unwrap().models[0].label,
        "Discovery process"
    );
    let mut request = fixture.request();
    let (binding, first) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    let (_, second) = fixture.turn(request.clone()).await;
    let processes = fixture.processes();
    assert_eq!(processes.len(), 2);
    assert_eq!(first, format!("pid={},connector=connecting", processes[1]));
    assert_eq!(second, format!("pid={},connector=ready", processes[1]));

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();
    assert_exited(processes[1]).await;
    assert_eq!(
        router.capabilities(Provider::Claude).await.unwrap().models[0].label,
        "Turn process"
    );
    assert_eq!(fixture.processes().len(), 2);
    let (_, next) = fixture.turn(request).await;
    assert!(next.ends_with("connector=connecting"));
    assert_eq!(fixture.processes().len(), 3);
    assert_eq!(
        router.refresh(Provider::Claude).await.unwrap().models[0].label,
        "Discovery process"
    );
    assert_eq!(fixture.processes().len(), 4);
}

#[tokio::test]
async fn every_new_turn_process_waits_for_mcp_servers_and_says_so() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, _, first) = fixture.turn_with_activity(request.clone()).await;
    request.binding = Some(binding);
    let (_, _, reused) = fixture.turn_with_activity(request.clone()).await;
    let parked = fixture.processes()[0];

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    assert_exited(parked).await;
    let (_, _, resumed) = fixture.turn_with_activity(request.clone()).await;

    // A new session's first message needs its connectors too. A reused process waits for
    // nothing, and model discovery needs no tools.
    assert_eq!(fixture.waits(), ["new 0", "resume 0"]);
    assert_eq!(first[..2], [Activity::Connecting, Activity::Working]);
    assert!(!reused.contains(&Activity::Connecting));
    assert_eq!(resumed[..2], [Activity::Connecting, Activity::Working]);

    // Compaction resumes the session in its own process, which waits the same way.
    fixture
        .router
        .compact(CompactionRequest {
            chat_id: request.chat_id,
            binding: request.binding.clone().unwrap(),
            workspace: request.workspace.clone(),
            settings: request.settings.clone(),
            instructions: request.instructions.clone(),
        })
        .await
        .unwrap();
    assert_eq!(fixture.waits().last().unwrap(), "resume 0");
}

#[derive(Default)]
struct Recorded(std::sync::Mutex<Vec<DiagnosticEvent>>);

impl DiagnosticLog for Recorded {
    fn record(&self, event: &DiagnosticEvent) {
        self.0.lock().unwrap().push(event.clone());
    }
}

#[tokio::test]
async fn diagnostics_carry_the_exit_time_and_each_request_size() {
    let recorded = Arc::new(Recorded::default());
    // The log is process-wide; no other test in this file installs one.
    assert!(install_diagnostic_log(recorded.clone()));
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    tokio::time::sleep(Duration::from_millis(300)).await;
    request.prompt = "crash".into();
    let (events, _stream) = mpsc::unbounded_channel();
    assert!(
        fixture
            .router
            .execute(request.clone(), events)
            .await
            .is_err()
    );

    let find = |kind: &str| {
        recorded
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.chat == Some(request.chat_id) && e.kind == kind)
            .map(|e| e.at)
    };
    let ended = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(at) = find("process_ended") {
                break at;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the crash should be recorded");
    let lifetime = (ended - find("process_spawned").unwrap()).num_milliseconds();
    assert!(lifetime >= 300, "recorded {lifetime} ms after the spawn");

    // Each request's size, as the API counted it, is in the log.
    let sizes: Vec<_> = recorded
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.chat == Some(request.chat_id) && e.kind == "frame")
        .filter_map(|e| e.facts.get("context_tokens").cloned())
        .collect();
    assert_eq!(sizes, [serde_json::json!(1102)]);
}

async fn assert_running(pid: u32) {
    let status = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .await
        .unwrap();
    assert!(status.success(), "the Claude child {pid} should still run");
}

#[tokio::test]
async fn background_work_keeps_its_process_and_its_follow_up_shows_as_its_own_turn() {
    let fixture = Fixture::new();
    let mut follow_ups = fixture.router.background_follow_ups().unwrap();
    assert!(fixture.router.background_follow_ups().is_none());
    let mut request = fixture.request();
    request.prompt = "background".into();
    let (binding, answer) = fixture.turn(request.clone()).await;
    assert_eq!(answer, "started");
    request.binding = Some(binding);
    let pid = fixture.processes()[0];

    // Past the idle and restart limits, the process stays: stopping it would stop the
    // background command, and then lose the reply Claude starts when it ends.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16 * 60)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_running(pid).await;

    // Another chat's turn does not take its place either.
    let (_, other) = fixture.turn(fixture.request()).await;
    assert!(other.starts_with("pid="));
    assert_running(pid).await;

    fs::write(fixture.root().join(format!("release-{pid}")), "").unwrap();
    let chat = tokio::time::timeout(Duration::from_secs(5), follow_ups.recv())
        .await
        .expect("the parked process starts a follow-up")
        .unwrap();
    assert_eq!(chat, request.chat_id);

    request.continuation = true;
    let (_, shown) = fixture.turn(request.clone()).await;
    assert_eq!(shown, "finished in background");
    assert_eq!(
        fixture.processes().len(),
        2,
        "the follow-up needs no new process"
    );

    // With the work done, the process expires like any other.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();
    assert_exited(pid).await;
}

#[tokio::test]
async fn background_tasks_ending_together_get_one_follow_up_with_the_reply() {
    let fixture = Fixture::new();
    let mut follow_ups = fixture.router.background_follow_ups().unwrap();
    let mut request = fixture.request();
    request.prompt = "background-twice".into();
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    let pid = fixture.processes()[0];
    fs::write(fixture.root().join(format!("release-{pid}")), "").unwrap();
    tokio::time::timeout(Duration::from_secs(5), follow_ups.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(follow_ups.try_recv().is_err(), "the empty turn is not one");

    request.continuation = true;
    let (_, shown) = fixture.turn(request).await;
    assert_eq!(shown, "finished in background");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(follow_ups.try_recv().is_err(), "nothing is left to show");
}

#[tokio::test]
async fn a_follow_up_a_later_turn_already_read_shows_nothing_and_keeps_the_process() {
    let fixture = Fixture::new();
    let mut follow_ups = fixture.router.background_follow_ups().unwrap();
    let mut request = fixture.request();
    request.prompt = "background".into();
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    let pid = fixture.processes()[0];
    fs::write(fixture.root().join(format!("release-{pid}")), "").unwrap();
    tokio::time::timeout(Duration::from_secs(5), follow_ups.recv())
        .await
        .unwrap()
        .unwrap();
    // Let Claude finish its own turn, then a message sent before the follow-up entry runs
    // skips that turn's frames as earlier ones.
    tokio::time::sleep(Duration::from_millis(200)).await;
    request.prompt = "hello".into();
    let (_, answer) = fixture.turn(request.clone()).await;
    assert_eq!(answer, format!("pid={pid},connector=ready"));

    request.continuation = true;
    let (events, mut stream) = mpsc::unbounded_channel();
    tokio::time::timeout(
        Duration::from_secs(5),
        fixture.router.execute(request.clone(), events),
    )
    .await
    .expect("nothing is left to wait for")
    .unwrap();
    while let Ok(event) = stream.try_recv() {
        assert!(!matches!(event, ExecutionEvent::TextDelta(_)), "{event:?}");
    }
    request.continuation = false;
    let (_, again) = fixture.turn(request).await;
    assert_eq!(again, format!("pid={pid},connector=ready"));
    assert_eq!(fixture.processes(), [pid]);
}

#[tokio::test]
async fn a_process_with_background_work_is_asked_to_stop_and_an_idle_one_is_killed() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    request.prompt = "background".into();
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    let busy = fixture.processes()[0];

    // A new effort restarts the process; its background command must not outlive it.
    request.settings.effort = Some("high".into());
    request.prompt = "hello".into();
    fixture.turn(request.clone()).await;
    assert!(fixture.root().join(format!("term-{busy}")).exists());

    // With nothing running in the background, it is killed at once, as before.
    let idle = fixture.processes()[1];
    request.settings.effort = Some("low".into());
    fixture.turn(request).await;
    assert_exited(idle).await;
    assert!(!fixture.root().join(format!("term-{idle}")).exists());
}

#[tokio::test]
async fn quitting_asks_every_claude_process_to_stop() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    request.prompt = "background".into();
    fixture.turn(request).await;
    fixture.turn(fixture.request()).await;
    let [busy, parked] = fixture.processes()[..] else {
        panic!("two processes");
    };
    fixture.router.stop_agent_processes();
    // The app exits next and the system reaps them; here, each one's own record shows it.
    for pid in [busy, parked] {
        let stopped = fixture.root().join(format!("term-{pid}"));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !stopped.exists() {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("asked to stop");
    }
}

#[tokio::test]
async fn stopping_a_turn_asks_claude_to_stop_its_command() {
    let fixture = Arc::new(Fixture::new());
    let mut request = fixture.request();
    request.prompt = "slow".into();
    let running = fixture.clone();
    let turn = tokio::spawn(async move {
        let (events, _stream) = mpsc::unbounded_channel();
        running.router.execute(request, events).await
    });
    let pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pid) = fs::read_to_string(fixture.root().join("starts"))
                .ok()
                .and_then(|starts| starts.lines().last().map(str::to_owned))
                && fixture.root().join(format!("running-{pid}")).exists()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the turn should start");
    // What Stop does.
    turn.abort();
    assert!(turn.await.unwrap_err().is_cancelled());
    // Killed outright, Claude would leave its command running; closing its input does not
    // stop it either.
    let stopped = fixture.root().join(format!("term-{pid}"));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !stopped.exists() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("asked to stop");
}

#[tokio::test]
async fn a_follow_up_whose_process_is_gone_shows_nothing() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    request.continuation = true;
    // The process is parked for this chat, but another chat's turn replaced it.
    fixture.turn(fixture.request()).await;
    let (events, mut stream) = mpsc::unbounded_channel();
    fixture.router.execute(request, events).await.unwrap();
    while let Ok(event) = stream.try_recv() {
        assert!(!matches!(event, ExecutionEvent::TextDelta(_)), "{event:?}");
    }
    assert_eq!(fixture.processes().len(), 2);
}

#[tokio::test]
async fn startup_changes_compaction_and_fresh_sessions_reap_old_children() {
    let fixture = Fixture::new();
    let mut request = fixture.request();
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding.clone());

    request.settings.effort = Some("high".into());
    fixture.turn(request.clone()).await;
    request.instructions.text = "new instructions".into();
    fixture.turn(request.clone()).await;
    let workspace = fixture.root().join("new-workspace");
    fs::create_dir(&workspace).unwrap();
    request.workspace = workspace.clone();
    fixture.turn(request.clone()).await;
    let file = workspace.join("sample.txt");
    fs::write(&file, "sample").unwrap();
    request.attachments.push(Attachment {
        id: "file".into(),
        name: "sample.txt".into(),
        path: file,
        mime_type: "text/plain".into(),
        byte_len: 6,
        preview_path: None,
    });
    fixture.turn(request.clone()).await;
    assert_eq!(fixture.processes().len(), 5);

    let outcome = fixture
        .router
        .compact(CompactionRequest {
            chat_id: request.chat_id,
            binding: binding.clone(),
            workspace,
            settings: request.settings.clone(),
            instructions: request.instructions.clone(),
        })
        .await
        .unwrap();
    assert_eq!(outcome, CompactionOutcome::Compacted);
    assert_eq!(fixture.processes().len(), 6);
    fixture.turn(request.clone()).await;
    let previous_pid = *fixture.processes().last().unwrap();
    request.binding = None; // The application clears the binding for a fresh provider session.
    let (fresh, _) = fixture.turn(request).await;
    assert_ne!(fresh.native_session_id, binding.native_session_id);
    assert_exited(previous_pid).await;
}

#[tokio::test]
async fn keeps_only_the_most_recent_chat_warm_and_resumes_after_a_crash() {
    let fixture = Fixture::new();
    let mut first = fixture.request();
    let (binding, _) = fixture.turn(first.clone()).await;
    first.binding = Some(binding);
    let old = fixture.processes()[0];
    fixture.turn(fixture.request()).await;
    assert_exited(old).await;

    fixture.turn(first.clone()).await;
    let cached = *fixture.processes().last().unwrap();
    let (events, _stream) = mpsc::unbounded_channel();
    let mut crash = first.clone();
    crash.prompt = "crash".into();
    assert!(fixture.router.execute(crash, events).await.is_err());
    assert_exited(cached).await;
    fixture.turn(first).await;
    assert_eq!(fixture.processes().len(), 4);
}

#[tokio::test]
async fn a_warm_process_keeps_its_linked_chat_token_and_never_takes_another() {
    let fixture = Fixture::new();
    let endpoint = |token: &str| LinkedChatsEndpoint {
        url: "http://127.0.0.1:9/mcp".into(),
        token: token.into(),
    };
    let mut request = fixture.request();
    request.linked_chats = Some(endpoint("token-a"));
    let (binding, _) = fixture.turn(request.clone()).await;
    request.binding = Some(binding);
    // Same chat, same token: the warm process is reused.
    fixture.turn(request.clone()).await;
    assert_eq!(fixture.processes().len(), 1);
    // A different token for the same chat (a new app launch) needs a new process.
    request.linked_chats = Some(endpoint("token-b"));
    fixture.turn(request.clone()).await;
    // Without linked chats the variable is not passed on.
    request.linked_chats = None;
    fixture.turn(request).await;
    assert_eq!(fixture.processes().len(), 3);
    // The token is in the environment only, never in the arguments.
    assert_eq!(fixture.tokens(), ["token-a 0", "token-b 0", "- 0"]);
}
