//! The local panel process path against a standalone fixture program that knows nothing about
//! this app: start, environment, ready, drafts, invalid input, end of file, failed start and
//! bounded shutdown. The window side is tested in `shell/panel.rs`.

use smaller_talk_infrastructure::{PanelEvent, PanelManifest, PanelProcess};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/local_panel.py");

struct Fixture {
    dir: tempfile::TempDir,
    project: PathBuf,
}

struct Running {
    process: Option<PanelProcess>,
    events: mpsc::UnboundedReceiver<PanelEvent>,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(dir.path().join("mode"), mode).unwrap();
        Self { dir, project }
    }

    fn manifest(&self, command: &str) -> PanelManifest {
        PanelManifest {
            id: "fixture".into(),
            name: "Fixture".into(),
            command: command.into(),
            include_chat_id: false,
            icon: Default::default(),
            args: vec![self.dir.path().display().to_string()],
        }
    }

    fn start(&self) -> Running {
        self.start_manifest(self.manifest(FIXTURE))
    }

    fn start_manifest(&self, manifest: PanelManifest) -> Running {
        let (sender, events) = mpsc::unbounded_channel();
        let process = PanelProcess::start(
            &tokio::runtime::Handle::current(),
            manifest,
            self.project.clone(),
            move |event| {
                let _ = sender.send(event);
            },
        );
        Running {
            process: Some(process),
            events,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn inject(&self, line: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path("inject.jsonl"))
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn pid(&self) -> String {
        std::fs::read_to_string(self.path("pid")).unwrap()
    }
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..400 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

impl Running {
    fn close(&self) {
        self.process.as_ref().unwrap().close();
    }

    async fn stop(&mut self) {
        self.process.take().unwrap().stop().await;
    }

    async fn next(&mut self) -> PanelEvent {
        tokio::time::timeout(Duration::from_secs(8), self.events.recv())
            .await
            .expect("no event")
            .expect("the event channel closed")
    }

    /// No further event arrives soon.
    async fn quiet(&mut self) {
        // A closed channel (the panel's task is done) is quiet too.
        let waited = tokio::time::timeout(Duration::from_millis(400), self.events.recv()).await;
        assert!(
            !matches!(waited, Ok(Some(_))),
            "unexpected event {waited:?}"
        );
    }

    async fn ready(&mut self) -> String {
        match self.next().await {
            PanelEvent::Ready(url) => url,
            other => panic!("expected ready, got {other:?}"),
        }
    }
}

fn draft(text: &str) -> String {
    serde_json::json!({"type": "draft", "text": text}).to_string()
}

#[tokio::test]
async fn opens_with_the_project_a_minimal_environment_and_closes_gracefully() {
    let fixture = Fixture::new("normal");
    let mut panel = fixture.start();
    let url = panel.ready().await;
    assert!(url.starts_with("http://127.0.0.1:") && url.ends_with('/'));

    // The page is served, though the host never fetches it itself.
    let port: u16 = url["http://127.0.0.1:".len()..url.len() - 1]
        .parse()
        .unwrap();
    let mut page = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    page.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
    let mut body = String::new();
    page.read_to_string(&mut body).await.unwrap();
    assert!(body.contains("Fixture panel"));

    let env: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture.path("env.json")).unwrap()).unwrap();
    let keys: Vec<_> = env["env"].as_object().unwrap().keys().cloned().collect();
    // The runtime itself may add a locale or encoding hint; nothing else passes through.
    let allowed = [
        "HOME",
        "PATH",
        "LANG",
        "LC_CTYPE",
        "__CF_USER_TEXT_ENCODING",
    ];
    assert!(
        keys.iter().all(|key| allowed.contains(&key.as_str())),
        "{keys:?}"
    );
    assert_eq!(
        env["env"]["PATH"],
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
    );
    assert_eq!(env["env"]["HOME"], std::env::var("HOME").unwrap());
    let fixtures = Path::new(FIXTURE).parent().unwrap().canonicalize().unwrap();
    assert_eq!(
        Path::new(env["cwd"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        fixtures
    );

    // The only thing the host says is where the project is, and the pipe stays open.
    eventually("the open line", || {
        std::fs::read_to_string(fixture.path("received.jsonl")).is_ok_and(|s| s.contains('\n'))
    })
    .await;
    let received = std::fs::read_to_string(fixture.path("received.jsonl")).unwrap();
    let lines: Vec<serde_json::Value> = received
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines,
        [serde_json::json!({"type": "open", "protocol": 1, "project": fixture.project})]
    );
    assert!(!fixture.path("closed").exists());

    // An explicit draft reaches the host exactly as written, newlines and Unicode included.
    fixture.inject(&draft("Line one\n  indented\té\n$skill and `code`"));
    assert_eq!(
        panel.next().await,
        PanelEvent::Draft("Line one\n  indented\té\n$skill and `code`".into())
    );
    fixture.inject(r#"{"type":"error","text":"Could not refresh"}"#);
    assert_eq!(
        panel.next().await,
        PanelEvent::Error("Could not refresh".into())
    );

    // Closing returns at once; the program sees stdin close, exits and is not reported as ended.
    let closing = Instant::now();
    panel.close();
    assert!(closing.elapsed() < Duration::from_millis(100));
    eventually("stdin to close", || fixture.path("closed").exists()).await;
    let pid = fixture.pid();
    eventually("the program to exit", || !alive(&pid)).await;
    panel.quiet().await;
}

#[tokio::test]
async fn invalid_input_is_dropped_and_never_becomes_a_draft_or_a_page() {
    let fixture = Fixture::new("bad_url");
    let mut panel = fixture.start();
    // The program's own bad address is ignored. So is everything below, which arrives before
    // a good ready line; only that line produces an event.
    for line in [
        draft("before ready"),
        r#"{"type":"ready","url":"http://127.0.0.1:80/x"}"#.into(),
        "not json".into(),
        r#"{"type":"send","text":"hi"}"#.into(),
    ] {
        fixture.inject(&line);
    }
    fixture.inject(r#"{"type":"ready","url":"http://127.0.0.1:4321/"}"#);
    assert_eq!(panel.ready().await, "http://127.0.0.1:4321/");
    for line in [
        r#"{"type":"ready","url":"http://127.0.0.1:4322/"}"#.to_owned(),
        draft(""),
        draft("   "),
        draft("nul\u{0}byte"),
        draft("escape\u{1b}[31m"),
        draft("carriage\rreturn"),
        draft(&"x".repeat(8193)),
        "[]".into(),
    ] {
        fixture.inject(&line);
    }
    // The limit is in bytes: 8192 bytes pass, one more does not.
    let exact = "é".repeat(4096);
    fixture.inject(&draft(&exact));
    assert_eq!(panel.next().await, PanelEvent::Draft(exact));
    panel.quiet().await;
    panel.stop().await;
}

#[tokio::test]
async fn an_oversized_line_is_skipped_and_the_panel_still_works() {
    let fixture = Fixture::new("big");
    let mut panel = fixture.start();
    panel.ready().await;
    panel.stop().await;
}

#[tokio::test]
async fn too_many_invalid_lines_end_the_panel() {
    let fixture = Fixture::new("junk");
    let mut panel = fixture.start();
    assert_eq!(
        panel.next().await,
        PanelEvent::Ended("the panel sent too many invalid lines".into())
    );
    let pid = fixture.pid();
    eventually("the program to be gone", || !alive(&pid)).await;
}

#[tokio::test]
async fn end_of_file_is_reported_once_before_and_after_ready() {
    let fixture = Fixture::new("exit_early");
    let mut panel = fixture.start();
    assert_eq!(
        panel.next().await,
        PanelEvent::Ended("the panel exited before it was ready".into())
    );
    panel.quiet().await;

    let fixture = Fixture::new("exit_ready");
    let mut panel = fixture.start();
    panel.ready().await;
    assert_eq!(
        panel.next().await,
        PanelEvent::Ended("the panel exited".into())
    );
    panel.quiet().await;
}

#[tokio::test]
async fn a_program_that_cannot_start_is_reported() {
    let fixture = Fixture::new("normal");
    let missing = fixture.manifest(&fixture.path("missing").display().to_string());
    let mut panel = fixture.start_manifest(missing);
    let PanelEvent::Ended(why) = panel.next().await else {
        panic!("expected an end");
    };
    assert!(why.contains("not an executable file"), "{why}");

    // A file without the execute bit is refused the same way.
    let plain = fixture.path("plain.py");
    std::fs::write(&plain, "#!/usr/bin/env python3\n").unwrap();
    let mut panel = fixture.start_manifest(fixture.manifest(&plain.display().to_string()));
    let PanelEvent::Ended(why) = panel.next().await else {
        panic!("expected an end");
    };
    assert!(why.contains("not an executable file"), "{why}");
    assert!(!fixture.path("pid").exists());
}

#[tokio::test]
async fn a_program_that_ignores_close_is_killed_within_the_grace() {
    let fixture = Fixture::new("ignore_close");
    let mut panel = fixture.start();
    panel.ready().await;
    let pid = fixture.pid();
    assert!(alive(&pid));
    let started = Instant::now();
    panel.stop().await;
    eventually("stdin to close", || fixture.path("closed").exists()).await;
    assert!(!alive(&pid), "the program was left running");
    assert!(started.elapsed() < Duration::from_secs(5));
    panel.quiet().await;
}

#[tokio::test]
async fn dropping_the_handle_closes_the_program() {
    let fixture = Fixture::new("normal");
    let mut panel = fixture.start();
    panel.ready().await;
    let pid = fixture.pid();
    let Running {
        process,
        events: _events,
    } = panel;
    drop(process);
    eventually("the program to exit", || !alive(&pid)).await;
}

#[test]
fn quit_can_poll_panel_shutdown_outside_tokio() {
    use std::task::{Context, Waker};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = Fixture::new("normal");
    let mut panel = runtime.block_on(async { fixture.start() });
    assert!(matches!(
        runtime.block_on(panel.next()),
        PanelEvent::Ready(_)
    ));
    let mut quit = std::pin::pin!(panel.stop());
    // The app quit hook first polls on the GPUI thread without a Tokio reactor.
    assert!(
        quit.as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    runtime.block_on(quit);
    assert!(!alive(&fixture.pid()));
}

#[tokio::test]
async fn saved_chat_identity_is_opt_in_without_pairing_metadata() {
    for enabled in [false, true] {
        let fixture = Fixture::new("normal");
        let mut manifest = fixture.manifest(FIXTURE);
        manifest.include_chat_id = enabled;
        let chat = uuid::Uuid::new_v4();
        let (sender, mut events) = mpsc::unbounded_channel();
        let process = PanelProcess::start_for_chat(
            &tokio::runtime::Handle::current(),
            manifest,
            fixture.project.clone(),
            Some(chat),
            None,
            move |event| {
                let _ = sender.send(event);
            },
        );
        assert!(matches!(events.recv().await, Some(PanelEvent::Ready(_))));
        let mut expected =
            serde_json::json!({"type":"open","protocol":1,"project":fixture.project});
        if enabled {
            expected["chat"] = serde_json::json!(chat);
        }
        eventually("fixture open message", || {
            std::fs::read_to_string(fixture.path("received.jsonl"))
                .is_ok_and(|line| line.ends_with('\n'))
        })
        .await;
        let actual: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(fixture.path("received.jsonl")).unwrap())
                .unwrap();
        assert_eq!(actual, expected);
        process.stop().await;
    }
}
