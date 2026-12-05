//! Commands the user runs from a reply: a pseudo-terminal, a terminal screen model, and
//! the environment of the user's shell.

use smaller_talk_application::{
    CommandRunner, RunControl, RunEvent, RunHandle, RunRequest, RunStatus, TerminalKey, cap_output,
};
use std::{
    ffi::OsString,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{ffi::OsStringExt, process::ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout},
};

const ROWS: u16 = 24;
const COLUMNS: u16 = 120;
const SCROLLBACK: usize = 5_000;
/// Lines of terminal text a running command reports.
const TAIL_LINES: usize = 200;
/// Output is reported at most this often.
const REPORT_EVERY: Duration = Duration::from_millis(50);
/// How often a quiet terminal's input mode is checked: a prompt may change it silently.
const MODE_EVERY: Duration = Duration::from_millis(200);
/// How long an interrupted command has before its process group is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// Output still buffered when the command exits is read until the terminal is quiet.
const DRAIN_QUIET: Duration = Duration::from_millis(50);
const DRAIN_LIMIT: Duration = Duration::from_millis(500);
/// Typed input a command has not read yet.
const INPUT_LIMIT: usize = 64 * 1024;

const CAPTURE_LIMIT: Duration = Duration::from_secs(10);
const CAPTURE_BYTES: usize = 4 * 1024 * 1024;
const ENV_BEGIN: &[u8] = b"\0__ST_ENV_BEGIN__\0";
const ENV_END: &[u8] = b"__ST_ENV_END__\0";
const ENV_SCRIPT: &str =
    r#"printf "\0__ST_ENV_BEGIN__\0"; /usr/bin/env -0; printf "__ST_ENV_END__\0""#;

pub type Environment = Vec<(OsString, OsString)>;

pub struct PtyCommandRunner {
    runtime: tokio::runtime::Handle,
    shell: PathBuf,
    environment: watch::Receiver<Option<Arc<Environment>>>,
    /// Taken by whoever starts the capture, so that it happens at most once.
    capture: Mutex<Option<watch::Sender<Option<Arc<Environment>>>>>,
    released: Option<fn()>,
}

impl PtyCommandRunner {
    /// Runs commands with the environment of the user's login shell: an app started from
    /// Finder otherwise has a minimal `PATH`. The shell is not started until
    /// [`CommandRunner::prepare`] or the first run.
    pub fn new(runtime: tokio::runtime::Handle, shell: PathBuf) -> Self {
        let (capture, environment) = watch::channel(None);
        Self {
            runtime,
            shell,
            environment,
            capture: Mutex::new(Some(capture)),
            released: None,
        }
    }

    /// A runner with a given environment, without asking a shell for one.
    pub fn with_environment(
        runtime: tokio::runtime::Handle,
        shell: PathBuf,
        environment: Environment,
    ) -> Self {
        let (_, environment) = watch::channel(Some(Arc::new(environment)));
        Self {
            runtime,
            shell,
            environment,
            capture: Mutex::new(None),
            released: None,
        }
    }

    /// Calls `released` after each run has freed its terminal and scrollback, on the
    /// thread that freed them, so that the app can return that memory to the system.
    pub fn when_released(mut self, released: fn()) -> Self {
        self.released = Some(released);
        self
    }
}

impl CommandRunner for PtyCommandRunner {
    fn prepare(&self) {
        let capture = self
            .capture
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(captured) = capture else {
            return;
        };
        let shell = self.shell.clone();
        self.runtime.spawn(async move {
            let environment = capture_environment(&shell, CAPTURE_LIMIT)
                .await
                .unwrap_or_else(own_environment);
            let _ = captured.send(Some(Arc::new(environment)));
        });
    }

    fn start(&self, request: RunRequest, events: mpsc::UnboundedSender<RunEvent>) -> RunHandle {
        self.prepare();
        let (control, commands) = mpsc::unbounded_channel();
        let process = Arc::new(Mutex::new(Process::default()));
        let run = Run {
            shell: self.shell.clone(),
            environment: self.environment.clone(),
            request,
            process: process.clone(),
        };
        let released = self.released;
        self.runtime.spawn(async move {
            let (status, text) = match run.drive(commands, &events).await {
                Ok(done) => done,
                Err(error) => (RunStatus::Failed(error), String::new()),
            };
            if let Some(released) = released {
                released();
            }
            let _ = events.send(RunEvent::Exited { status, text });
        });
        RunHandle::new(Arc::new(Control { control, process }))
    }
}

/// The running command's process group, shared so that it can be killed at once.
#[derive(Default)]
struct Process {
    group: Option<rustix::process::Pid>,
    killed: bool,
}

impl Process {
    fn kill_group(&self) {
        if let Some(group) = self.group {
            // Fails only when nothing is left in the group.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

fn lock(process: &Mutex<Process>) -> std::sync::MutexGuard<'_, Process> {
    process.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Message {
    Stop,
    Input(Vec<u8>),
    Key(TerminalKey),
}

struct Control {
    control: mpsc::UnboundedSender<Message>,
    process: Arc<Mutex<Process>>,
}

impl RunControl for Control {
    fn stop(&self) {
        let _ = self.control.send(Message::Stop);
    }
    fn kill(&self) {
        {
            let mut process = lock(&self.process);
            process.killed = true;
            process.kill_group();
        }
        // Ends a run that is still waiting to start.
        let _ = self.control.send(Message::Stop);
    }
    fn send_input(&self, bytes: Vec<u8>) {
        let _ = self.control.send(Message::Input(bytes));
    }
    fn press(&self, key: TerminalKey) {
        let _ = self.control.send(Message::Key(key));
    }
}

struct Run {
    shell: PathBuf,
    environment: watch::Receiver<Option<Arc<Environment>>>,
    request: RunRequest,
    process: Arc<Mutex<Process>>,
}

impl Run {
    async fn drive(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Message>,
        events: &mpsc::UnboundedSender<RunEvent>,
    ) -> Result<(RunStatus, String), String> {
        let mut listening = true;
        let environment = {
            let captured = self.environment.wait_for(Option::is_some);
            tokio::pin!(captured);
            loop {
                tokio::select! {
                    value = &mut captured => break value.ok().and_then(|v| v.clone()),
                    message = commands.recv(), if listening => match message {
                        Some(Message::Stop) => return Ok((RunStatus::Stopped, String::new())),
                        Some(Message::Input(_) | Message::Key(_)) => {}
                        None => listening = false,
                    },
                }
            }
        };
        let environment = environment.unwrap_or_else(|| Arc::new(own_environment()));

        let failed = |error: pty_process::Error| format!("Could not open a terminal: {error}");
        let (mut pty, pts) = pty_process::open().map_err(failed)?;
        pty.resize(pty_process::Size::new(ROWS, COLUMNS))
            .map_err(failed)?;
        // A second descriptor, to read the input mode while the terminal is borrowed.
        let terminal: OwnedFd = pty
            .as_fd()
            .try_clone_to_owned()
            .map_err(|error| format!("Could not open a terminal: {error}"))?;
        let command = pty_process::Command::new(&self.shell)
            .arg("-c")
            .arg(&self.request.command)
            .env_clear()
            .envs(environment.iter().map(|(k, v)| (k, v)))
            .env("TERM", "xterm-256color")
            .env("PWD", &self.request.folder)
            .current_dir(&self.request.folder)
            .kill_on_drop(true);
        let mut child: Child = {
            // Held across the spawn so that a kill cannot fall between it and the group.
            let mut process = lock(&self.process);
            if process.killed {
                return Ok((RunStatus::Stopped, String::new()));
            }
            let child = command
                .spawn(pts)
                .map_err(|error| format!("Could not start {}: {error}", self.shell.display()))?;
            process.group = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(rustix::process::Pid::from_raw);
            child
        };
        let _ = events.send(RunEvent::Started);

        let mut screen = Screen::new();
        let mut report = Report::default();
        let (mut reader, mut writer) = pty.split();
        let mut buffer = vec![0u8; 16 * 1024];
        let mut input: Vec<u8> = Vec::new();
        let mut open = true;
        let mut stopped = false;
        let mut kill_at: Option<Instant> = None;
        let mut report_at: Option<Instant> = None;
        let mut mode_at = Instant::now() + MODE_EVERY;
        let status = loop {
            tokio::select! {
                read = reader.read(&mut buffer), if open => match read {
                    // The command may live on without its terminal; wait for it to exit.
                    Ok(0) | Err(_) => open = false,
                    Ok(count) => {
                        screen.process(&buffer[..count]);
                        report_at.get_or_insert_with(|| report.earliest());
                    }
                },
                status = child.wait() => {
                    let status = status.map_err(|e| format!("Could not wait for the command: {e}"));
                    let end = Instant::now() + DRAIN_LIMIT;
                    while open && Instant::now() < end {
                        match timeout(DRAIN_QUIET, reader.read(&mut buffer)).await {
                            Ok(Ok(count)) if count > 0 => screen.process(&buffer[..count]),
                            _ => break,
                        }
                    }
                    break status;
                }
                written = writer.write(&input), if !input.is_empty() => match written {
                    Ok(count) => { input.drain(..count); }
                    Err(_) => input.clear(),
                },
                message = commands.recv(), if listening => match message {
                    Some(Message::Stop) => {
                        if !stopped {
                            stopped = true;
                            // Ctrl-C goes first, ahead of anything still waiting to be read.
                            input = vec![0x03];
                            kill_at = Some(Instant::now() + STOP_GRACE);
                        }
                    }
                    Some(Message::Input(bytes)) => {
                        if !stopped {
                            type_ahead(&mut input, &bytes);
                        }
                    }
                    Some(Message::Key(key)) => {
                        // Read here, where the mode the command last asked for is known.
                        if !stopped {
                            let application = screen.parser.screen().application_cursor();
                            type_ahead(&mut input, key_bytes(key, application));
                        }
                    }
                    None => listening = false,
                },
                _ = sleep_until(kill_at.unwrap_or_else(Instant::now)), if kill_at.is_some() => {
                    kill_at = None;
                    lock(&self.process).kill_group();
                }
                _ = sleep_until(report_at.unwrap_or_else(Instant::now)), if report_at.is_some() => {
                    report_at = None;
                    report.send(&mut screen, &terminal, events);
                }
                _ = sleep_until(mode_at) => {
                    mode_at = Instant::now() + MODE_EVERY;
                    if report.line_mode.unwrap_or(true) != line_mode(&terminal) {
                        report_at.get_or_insert_with(|| report.earliest());
                    }
                }
            }
        };
        let killed = {
            let mut process = lock(&self.process);
            if stopped || process.killed {
                // The shell is gone, but a child that ignored the interrupt may not be.
                process.kill_group();
            }
            process.group = None;
            process.killed
        };
        report.send(&mut screen, &terminal, events);
        let status = if stopped || killed {
            RunStatus::Stopped
        } else {
            exit_status(status?)
        };
        Ok((status, cap_output(&screen.all_text())))
    }
}

fn type_ahead(input: &mut Vec<u8>, bytes: &[u8]) {
    if input.len() + bytes.len() <= INPUT_LIMIT {
        input.extend_from_slice(bytes);
    }
}

/// What a terminal sends for `key`. A program that asks for application cursor keys
/// expects the arrows in that form. Return is a carriage return in either mode, which a
/// terminal reading lines turns into a newline.
fn key_bytes(key: TerminalKey, application_cursor: bool) -> &'static [u8] {
    match (key, application_cursor) {
        (TerminalKey::Up, false) => b"\x1b[A",
        (TerminalKey::Up, true) => b"\x1bOA",
        (TerminalKey::Down, false) => b"\x1b[B",
        (TerminalKey::Down, true) => b"\x1bOB",
        (TerminalKey::Enter, _) => b"\r",
    }
}

fn exit_status(status: ExitStatus) -> RunStatus {
    match (status.code(), status.signal()) {
        (Some(code), _) => RunStatus::Exited(code),
        (None, Some(signal)) => RunStatus::Signaled(signal),
        (None, None) => RunStatus::Failed("The command ended without a status".into()),
    }
}

/// Whether the terminal collects whole lines. Prompts that read single keys turn it off.
fn line_mode(terminal: &OwnedFd) -> bool {
    rustix::termios::tcgetattr(terminal).map_or(true, |modes| {
        modes
            .local_modes
            .contains(rustix::termios::LocalModes::ICANON)
    })
}

/// What was last reported, so that only changes are sent.
#[derive(Default)]
struct Report {
    tail: String,
    total_lines: usize,
    line_mode: Option<bool>,
    sent_at: Option<Instant>,
}

impl Report {
    fn earliest(&self) -> Instant {
        let now = Instant::now();
        self.sent_at.map_or(now, |at| now.max(at + REPORT_EVERY))
    }

    fn send(
        &mut self,
        screen: &mut Screen,
        terminal: &OwnedFd,
        events: &mpsc::UnboundedSender<RunEvent>,
    ) {
        let (tail, total_lines) = screen.tail();
        let mode = line_mode(terminal);
        if tail == self.tail && total_lines == self.total_lines && self.line_mode == Some(mode) {
            return;
        }
        self.tail.clone_from(&tail);
        self.total_lines = total_lines;
        self.line_mode = Some(mode);
        self.sent_at = Some(Instant::now());
        let _ = events.send(RunEvent::Output {
            tail,
            total_lines,
            line_mode: mode,
        });
    }
}

struct Screen {
    parser: vt100::Parser,
    line_feeds: usize,
}

impl Screen {
    fn new() -> Self {
        let size = |n| std::num::NonZeroU16::new(n).expect("a terminal has a size");
        Self {
            parser: vt100::Parser::new(size(ROWS), size(COLUMNS), SCROLLBACK),
            line_feeds: 0,
        }
    }

    fn process(&mut self, bytes: &[u8]) {
        self.line_feeds += bytes.iter().filter(|&&b| b == b'\n').count();
        self.parser.process(bytes);
    }

    /// The text from the `top`th row above the visible screen down to its last row.
    /// Rows that the terminal wrapped are joined again.
    fn text_above(&mut self, mut top: usize) -> String {
        let (rows, columns) = self.parser.screen().size();
        let rows = usize::from(rows.get());
        let mut out = String::new();
        let push = |screen: &vt100::Screen, take: usize, out: &mut String| {
            for (i, line) in screen.rows(0, columns.get()).take(take).enumerate() {
                out.push_str(&line);
                if !screen.row_wrapped(i as u16) {
                    out.push('\n');
                }
            }
        };
        self.parser.screen_mut().set_scrollback(top);
        top = self.parser.screen().scrollback();
        while top > 0 {
            let take = top.min(rows);
            push(self.parser.screen(), take, &mut out);
            top -= take;
            self.parser.screen_mut().set_scrollback(top);
        }
        push(self.parser.screen(), rows, &mut out);
        self.parser.screen_mut().set_scrollback(0);
        out.truncate(out.trim_end().len());
        out
    }

    /// The last lines of text, and how many lines there are in all.
    fn tail(&mut self) -> (String, usize) {
        let above = self.parser.screen().scrollback_len();
        let text = self.text_above(above.min(TAIL_LINES));
        let mut start = text.len();
        let mut kept = 0;
        for line in text.rsplit('\n').take(TAIL_LINES) {
            start = start.saturating_sub(line.len() + usize::from(kept > 0));
            kept += 1;
        }
        if text.is_empty() {
            kept = 0;
        }
        let cut = above > TAIL_LINES || start > 0;
        let total = if cut {
            self.line_feeds.max(kept + 1)
        } else {
            kept
        };
        (text[start..].to_owned(), total)
    }

    /// Everything still held. Past the scrollback limit the oldest output is gone.
    fn all_text(&mut self) -> String {
        let full = self.parser.screen().scrollback_len() >= SCROLLBACK;
        let text = self.text_above(usize::MAX);
        if full {
            format!("[earlier output was not kept]\n{text}")
        } else {
            text
        }
    }
}

fn own_environment() -> Environment {
    std::env::vars_os().collect()
}

/// The environment of `shell` run as an interactive login shell, or `None` if it fails
/// or takes longer than `limit`.
pub async fn capture_environment(shell: &Path, limit: Duration) -> Option<Environment> {
    // Its own terminal and session: an interactive shell must not take over the one the
    // app may have been started from.
    let (mut pty, pts) = pty_process::open().ok()?;
    let mut child = pty_process::Command::new(shell)
        .arg("-lic")
        .arg(ENV_SCRIPT)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn(pts)
        .ok()?;
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw);
    let mut stdout = child.stdout.take()?;
    // Startup files may write to the terminal itself; keep it drained.
    let drain = async move {
        let mut sink = [0u8; 4096];
        while matches!(pty.read(&mut sink).await, Ok(count) if count > 0) {}
        std::future::pending::<()>().await;
    };
    let read = async {
        let mut output = Vec::new();
        let mut buffer = [0u8; 16 * 1024];
        // A background process started by the shell may keep the pipe open, so the end
        // marker, not end of file, ends the read.
        loop {
            let count = stdout.read(&mut buffer).await.ok()?;
            output.extend_from_slice(&buffer[..count]);
            if let Some(environment) = parse_environment(&output) {
                return Some(environment);
            }
            if count == 0 || output.len() > CAPTURE_BYTES {
                return None;
            }
        }
    };
    let captured = tokio::select! {
        captured = timeout(limit, read) => captured.ok().flatten(),
        () = drain => None,
    };
    let exited = captured.is_some() && timeout(Duration::from_secs(1), child.wait()).await.is_ok();
    if !exited && let Some(group) = group {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        let _ = child.wait().await;
    }
    captured
}

/// The `NAME=value` pairs between the markers, each ending in a NUL byte.
fn parse_environment(output: &[u8]) -> Option<Environment> {
    let find = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    };
    let start = find(output, ENV_BEGIN)? + ENV_BEGIN.len();
    let length = find(&output[start..], ENV_END)?;
    let environment: Environment = output[start..start + length]
        .split(|&b| b == 0)
        .filter_map(|pair| {
            let equals = pair.iter().position(|&b| b == b'=').filter(|&i| i > 0)?;
            Some((
                OsString::from_vec(pair[..equals].to_vec()),
                OsString::from_vec(pair[equals + 1..].to_vec()),
            ))
        })
        .collect();
    (!environment.is_empty()).then_some(environment)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_is_read_between_the_markers_only() {
        let mut output = b"welcome\n".to_vec();
        output.extend_from_slice(ENV_BEGIN);
        output.extend_from_slice(b"PATH=/a:/b\0EMPTY=\0MULTI=one\ntwo=three\0");
        output.extend_from_slice(ENV_END);
        output.extend_from_slice(b"goodbye=1\0");
        let pairs = parse_environment(&output).unwrap();
        let pairs: Vec<_> = pairs
            .iter()
            .map(|(k, v)| (k.to_str().unwrap(), v.to_str().unwrap()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("PATH", "/a:/b"),
                ("EMPTY", ""),
                ("MULTI", "one\ntwo=three")
            ]
        );
    }

    #[test]
    fn an_incomplete_capture_is_rejected() {
        assert_eq!(parse_environment(b"PATH=/a\0"), None);
        let mut output = ENV_BEGIN.to_vec();
        output.extend_from_slice(b"PATH=/a\0");
        assert_eq!(parse_environment(&output), None);
        output.extend_from_slice(ENV_END);
        assert!(parse_environment(&output).is_some());
    }

    #[test]
    fn keys_follow_the_cursor_mode_the_command_asked_for() {
        use TerminalKey::{Down, Enter, Up};
        let mut screen = Screen::new();
        let sent = |screen: &Screen| {
            [Up, Down, Enter].map(|key| key_bytes(key, screen.parser.screen().application_cursor()))
        };
        let normal: [&[u8]; 3] = [b"\x1b[A", b"\x1b[B", b"\r"];
        assert_eq!(sent(&screen), normal);
        screen.process(b"\x1b[?1h");
        let application: [&[u8]; 3] = [b"\x1bOA", b"\x1bOB", b"\r"];
        assert_eq!(sent(&screen), application);
        screen.process(b"\x1b[?1l");
        assert_eq!(sent(&screen), normal);
    }

    #[test]
    fn the_tail_is_the_last_lines_and_the_total_counts_them_all() {
        let mut screen = Screen::new();
        assert_eq!(screen.tail(), (String::new(), 0));
        screen.process(b"one\r\ntwo\r\n");
        assert_eq!(screen.tail(), ("one\ntwo".into(), 2));
        let mut screen = Screen::new();
        for i in 1..=10_000 {
            screen.process(format!("line {i}\r\n").as_bytes());
        }
        let (tail, total) = screen.tail();
        assert_eq!(tail.lines().count(), TAIL_LINES);
        assert!(tail.starts_with("line 9801\n"));
        assert!(tail.ends_with("line 10000"));
        assert_eq!(total, 10_000);
        let all = screen.all_text();
        assert!(all.starts_with("[earlier output was not kept]\nline "));
        assert!(all.ends_with("line 10000"));
    }
}
