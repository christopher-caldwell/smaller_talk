//! The command runner against real processes.

use smaller_talk_application::*;
use smaller_talk_infrastructure::{Environment, PtyCommandRunner, capture_environment};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(20);

fn environment() -> Environment {
    vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("GREETING".into(), "from the captured shell".into()),
    ]
}

fn runner(shell: &str) -> PtyCommandRunner {
    PtyCommandRunner::with_environment(
        tokio::runtime::Handle::current(),
        shell.into(),
        environment(),
    )
}

struct Running {
    handle: RunHandle,
    events: UnboundedReceiver<RunEvent>,
}

impl Running {
    fn start(runner: &PtyCommandRunner, folder: &Path, command: &str) -> Self {
        let (sender, events) = unbounded_channel();
        let handle = runner.start(
            RunRequest {
                command: command.into(),
                folder: folder.into(),
            },
            sender,
        );
        Self { handle, events }
    }

    async fn next(&mut self) -> RunEvent {
        timeout(PATIENCE, self.events.recv())
            .await
            .expect("the command reported in time")
            .expect("the run ends with Exited")
    }

    /// Wait for output containing `text`; returns the reported input mode.
    async fn output(&mut self, text: &str) -> bool {
        loop {
            match self.next().await {
                RunEvent::Output {
                    tail, line_mode, ..
                } if tail.contains(text) => return line_mode,
                RunEvent::Exited { status, text: all } => {
                    panic!("exited ({status:?}) before {text:?}: {all}")
                }
                _ => {}
            }
        }
    }

    async fn exit(&mut self) -> (RunStatus, String) {
        loop {
            if let RunEvent::Exited { status, text } = self.next().await {
                return (status, text);
            }
        }
    }
}

async fn run(command: &str) -> (RunStatus, String) {
    let folder = tempfile::tempdir().unwrap();
    Running::start(&runner("/bin/sh"), folder.path(), command)
        .exit()
        .await
}

fn alive(pid: i32) -> bool {
    rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok()
}

async fn gone(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

async fn pid_in(file: &Path) -> i32 {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .filter(|text| text.ends_with('\n'))
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no process id in {file:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn exit_codes_and_death_by_signal_are_reported() {
    assert_eq!(
        run("echo hello").await,
        (RunStatus::Exited(0), "hello".into())
    );
    assert_eq!(run("exit 7").await.0, RunStatus::Exited(7));
    assert_eq!(run("kill -TERM $$").await.0, RunStatus::Signaled(15));
}

#[tokio::test]
async fn the_working_folder_and_environment_reach_the_command() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let (status, text) = Running::start(
        &runner("/bin/sh"),
        &folder,
        r#"pwd; echo "$GREETING"; echo "$TERM"; echo "home=$HOME"; test -t 0 && test -t 1 && echo tty; stty size"#,
    )
    .exit()
    .await;
    assert_eq!(status, RunStatus::Exited(0));
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        [
            folder.to_str().unwrap(),
            "from the captured shell",
            "xterm-256color",
            "home=",
            "tty",
            "24 120",
        ]
    );
}

#[tokio::test]
async fn a_missing_folder_or_shell_fails_without_running() {
    let (status, _) = Running::start(&runner("/bin/sh"), Path::new("/no/such/folder"), "true")
        .exit()
        .await;
    assert!(matches!(status, RunStatus::Failed(_)), "{status:?}");
    let folder = tempfile::tempdir().unwrap();
    let (status, _) = Running::start(&runner("/no/such/shell"), folder.path(), "true")
        .exit()
        .await;
    assert!(matches!(status, RunStatus::Failed(_)), "{status:?}");
}

#[tokio::test]
async fn stop_interrupts_and_reports_the_output_so_far() {
    let folder = tempfile::tempdir().unwrap();
    let mut run = Running::start(&runner("/bin/sh"), folder.path(), "echo started; sleep 60");
    run.output("started").await;
    let at = Instant::now();
    run.handle.stop();
    let (status, text) = run.exit().await;
    assert_eq!(status, RunStatus::Stopped);
    assert!(text.starts_with("started"), "{text}");
    // Ctrl-C was enough; the kill that follows two seconds later was not needed.
    assert!(at.elapsed() < Duration::from_millis(1500));
}

const STUBBORN: &str =
    r#"/bin/sh -c 'trap "" HUP INT TERM; echo $$ > pid; echo ready; sleep 60' & wait"#;

#[tokio::test]
async fn stop_leaves_no_survivors_even_when_signals_are_ignored() {
    for command in [
        STUBBORN,
        // The shell itself ignores the interrupt, so only the later kill ends it.
        r#"trap "" HUP INT TERM; echo $$ > pid; echo ready; sleep 60"#,
    ] {
        let folder = tempfile::tempdir().unwrap();
        let mut run = Running::start(&runner("/bin/sh"), folder.path(), command);
        run.output("ready").await;
        let pid = pid_in(&folder.path().join("pid")).await;
        assert!(alive(pid));
        run.handle.stop();
        assert_eq!(run.exit().await.0, RunStatus::Stopped);
        assert!(gone(pid).await, "{command} survived");
    }
}

#[tokio::test]
async fn kill_ends_the_whole_group_before_returning() {
    let folder = tempfile::tempdir().unwrap();
    let mut run = Running::start(&runner("/bin/sh"), folder.path(), STUBBORN);
    run.output("ready").await;
    let pid = pid_in(&folder.path().join("pid")).await;
    run.handle.kill();
    assert!(gone(pid).await);
    assert_eq!(run.exit().await.0, RunStatus::Stopped);
}

#[tokio::test]
async fn a_background_child_holding_the_terminal_does_not_hang_the_run() {
    let folder = tempfile::tempdir().unwrap();
    let at = Instant::now();
    let (status, text) = Running::start(
        &runner("/bin/sh"),
        folder.path(),
        r#"(trap "" HUP; exec sleep 60) & echo $! > pid; echo done"#,
    )
    .exit()
    .await;
    let pid = pid_in(&folder.path().join("pid")).await;
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).unwrap(),
        rustix::process::Signal::KILL,
    );
    assert_eq!((status, text), (RunStatus::Exited(0), "done".into()));
    assert!(at.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_flooding_background_child_does_not_hang_the_run() {
    let folder = tempfile::tempdir().unwrap();
    let (status, _) = Running::start(
        &runner("/bin/sh"),
        folder.path(),
        r#"(trap "" HUP; exec yes) & echo $! > pid; sleep 0.2"#,
    )
    .exit()
    .await;
    let pid = pid_in(&folder.path().join("pid")).await;
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).unwrap(),
        rustix::process::Signal::KILL,
    );
    assert_eq!(status, RunStatus::Exited(0));
}

#[tokio::test]
async fn text_longer_than_a_screen_is_whole_and_wrapped_lines_are_rejoined() {
    let (_, text) =
        run("seq 1 300; printf '%0350d\\n' 0; printf 'old\\rnew\\n'; echo '🦀 漢字'").await;
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 303);
    assert_eq!(lines[0], "1");
    assert_eq!(lines[299], "300");
    assert_eq!(lines[300], "0".repeat(350));
    assert_eq!(&lines[301..], ["new", "🦀 漢字"]);
}

#[tokio::test]
async fn past_the_scrollback_limit_the_end_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let mut run = Running::start(
        &runner("/bin/sh"),
        folder.path(),
        r#"seq -f 'line %.0f' 1 100000"#,
    );
    let mut last = None;
    let (status, text) = loop {
        match run.next().await {
            RunEvent::Output {
                tail, total_lines, ..
            } => last = Some((tail, total_lines)),
            RunEvent::Exited { status, text } => break (status, text),
            RunEvent::Started => {}
        }
    };
    assert_eq!(status, RunStatus::Exited(0));
    assert!(text.len() <= OUTPUT_LIMIT);
    assert!(text.starts_with("[earlier output was not kept]\n"));
    assert!(text.contains("lines omitted]"));
    assert!(text.ends_with("\nline 99999\nline 100000"));
    let (tail, total) = last.expect("output was reported");
    assert_eq!(total, 100_000);
    assert_eq!(tail.lines().count(), 200);
    assert!(tail.ends_with("line 100000"));
}

#[tokio::test]
async fn a_line_mode_prompt_is_answered_with_a_line() {
    let folder = tempfile::tempdir().unwrap();
    let mut run = Running::start(
        &runner("/bin/zsh"),
        folder.path(),
        r#"printf 'Continue? [y/N] '; read answer; echo "got=$answer""#,
    );
    assert!(run.output("Continue?").await, "line mode");
    run.handle.send_input(b"y\n".to_vec());
    let (status, text) = run.exit().await;
    assert_eq!(status, RunStatus::Exited(0));
    assert!(text.ends_with("got=y"), "{text}");
}

#[tokio::test]
async fn a_single_key_prompt_is_answered_with_one_key() {
    let folder = tempfile::tempdir().unwrap();
    let mut run = Running::start(
        &runner("/bin/zsh"),
        folder.path(),
        // The second prompt would receive any stray newline sent to the first.
        r#"read -q "first?Sure? "; echo; printf 'Name: '; read name; echo "$first/$name""#,
    );
    // The mode may be reported just after the prompt text.
    let mut line_mode = run.output("Sure?").await;
    while line_mode {
        line_mode = run.output("Sure?").await;
    }
    run.handle.send_input(b"y".to_vec());
    while !run.output("Name:").await {}
    run.handle.send_input(b"Ada\n".to_vec());
    let (_, text) = run.exit().await;
    assert!(text.ends_with("y/Ada"), "{text}");
}

fn script(folder: &Path, body: &str) -> PathBuf {
    let path = folder.join("shell");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn the_login_shell_environment_is_captured() {
    let environment = capture_environment(Path::new("/bin/sh"), PATIENCE)
        .await
        .expect("sh reports its environment");
    assert!(environment.iter().any(|(name, _)| name == "PATH"));

    // Noise from startup files, and a background process that keeps the pipe open.
    let folder = tempfile::tempdir().unwrap();
    let shell = script(
        folder.path(),
        r#"echo welcome; sleep 5 & export MARK=captured; eval "$2""#,
    );
    let at = Instant::now();
    let environment = capture_environment(&shell, PATIENCE).await.unwrap();
    assert!(at.elapsed() < Duration::from_secs(4));
    assert!(
        environment
            .iter()
            .any(|(name, value)| name == "MARK" && value == "captured")
    );
}

#[tokio::test]
async fn a_failing_or_slow_shell_gives_no_environment() {
    let folder = tempfile::tempdir().unwrap();
    let failing = script(folder.path(), "exit 1");
    assert_eq!(capture_environment(&failing, PATIENCE).await, None);

    let folder = tempfile::tempdir().unwrap();
    let slow = script(folder.path(), "sleep 60 & echo $! > \"$0.pid\"; wait");
    let at = Instant::now();
    // Long enough for a newly written script to start on a busy machine.
    assert_eq!(
        capture_environment(&slow, Duration::from_secs(5)).await,
        None
    );
    assert!(at.elapsed() < Duration::from_secs(20));
    assert!(gone(pid_in(&folder.path().join("shell.pid")).await).await);
}

#[tokio::test]
async fn a_failed_capture_falls_back_to_the_apps_environment_and_runs_wait_for_it() {
    let folder = tempfile::tempdir().unwrap();
    // Fails when asked for the environment, otherwise behaves as sh.
    let shell = script(
        folder.path(),
        r#"if [ "$1" = -lic ]; then sleep 0.3; exit 1; fi; exec /bin/sh "$@""#,
    );
    let runner = PtyCommandRunner::new(tokio::runtime::Handle::current(), shell);
    let (status, text) = Running::start(&runner, folder.path(), r#"echo "$HOME""#)
        .exit()
        .await;
    assert_eq!(status, RunStatus::Exited(0));
    assert_eq!(text, std::env::var("HOME").unwrap());
}

#[tokio::test]
async fn the_shell_is_not_started_until_needed_and_is_asked_only_once() {
    let folder = tempfile::tempdir().unwrap();
    let asked = folder.path().join("asked");
    let shell = script(
        folder.path(),
        &format!(
            r#"if [ "$1" = -lic ]; then echo asked >> "{}"; fi; exec /bin/sh "$@""#,
            asked.display()
        ),
    );
    let runner = PtyCommandRunner::new(tokio::runtime::Handle::current(), shell);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!asked.exists(), "making a runner started the shell");
    for _ in 0..2 {
        let (status, _) = Running::start(&runner, folder.path(), "true").exit().await;
        assert_eq!(status, RunStatus::Exited(0));
    }
    runner.prepare();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(std::fs::read_to_string(&asked).unwrap(), "asked\n");
}

#[tokio::test]
async fn preparing_asks_the_shell_before_the_first_run() {
    let folder = tempfile::tempdir().unwrap();
    let asked = folder.path().join("asked");
    let shell = script(
        folder.path(),
        &format!(r#"echo asked >> "{}"; exec /bin/sh "$@""#, asked.display()),
    );
    let runner = PtyCommandRunner::new(tokio::runtime::Handle::current(), shell);
    runner.prepare();
    runner.prepare();
    let deadline = std::time::Instant::now() + PATIENCE;
    while !asked.exists() {
        assert!(std::time::Instant::now() < deadline, "the shell never ran");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(std::fs::read_to_string(&asked).unwrap(), "asked\n");
}

#[tokio::test]
async fn memory_is_released_after_a_run_and_before_its_exit_is_reported() {
    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    let folder = tempfile::tempdir().unwrap();
    let runner = runner("/bin/zsh").when_released(|| {
        RELEASED.fetch_add(1, Ordering::SeqCst);
    });
    for runs in 1..=2 {
        let mut running = Running::start(&runner, folder.path(), "echo done");
        running.exit().await;
        assert_eq!(RELEASED.load(Ordering::SeqCst), runs);
    }
}

/// A picker like the ones that read single keys: it moves with the arrows, in either
/// form, and takes the choice on Return. It prints the sequences it read.
const PICKER: &str = r#"stty -icanon -echo -icrnl min 1 time 0
ESC=$(printf '\033') CR=$(printf '\r')
key() { c=$(dd bs=1 count=1 2>/dev/null; echo .); c=${c%.}; }
echo pick
n=1 seen=
while :; do
  key
  case $c in
    "$CR") break ;;
    "$ESC") key; s=$c; key; s=$s$c; seen="$seen $s"
      case $s in ?A) n=$((n - 1)) ;; ?B) n=$((n + 1)) ;; esac ;;
  esac
done
echo "chose $n after$seen""#;

#[tokio::test]
async fn a_raw_mode_picker_is_driven_with_arrows_and_enter() {
    let folder = tempfile::tempdir().unwrap();
    for (setup, sent) in [
        ("", "[B [B [A"),
        // The picker asks for application cursor keys before it draws.
        (r"printf '\033[?1h'; ", "OB OB OA"),
    ] {
        let command = format!("{setup}{PICKER}");
        let mut running = Running::start(&runner("/bin/sh"), folder.path(), &command);
        assert!(
            !running.output("pick").await,
            "the picker reads single keys"
        );
        for key in [
            TerminalKey::Down,
            TerminalKey::Down,
            TerminalKey::Up,
            TerminalKey::Enter,
        ] {
            running.handle.press(key);
        }
        let (status, text) = running.exit().await;
        assert_eq!(status, RunStatus::Exited(0), "{text}");
        assert!(text.ends_with(&format!("chose 2 after {sent}")), "{text}");
    }
}

#[tokio::test]
async fn enter_ends_the_line_of_a_prompt_reading_lines() {
    let folder = tempfile::tempdir().unwrap();
    let command = r#"printf 'Name? '; read name; echo "got [$name]""#;
    let mut running = Running::start(&runner("/bin/sh"), folder.path(), command);
    assert!(running.output("Name?").await);
    running.handle.press(TerminalKey::Enter);
    let (status, text) = running.exit().await;
    assert_eq!(status, RunStatus::Exited(0), "{text}");
    assert!(text.ends_with("got []"), "{text}");
}
