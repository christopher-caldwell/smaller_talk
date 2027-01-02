//! The local diagnostics log, and the evidence Gather logs reads from this Mac.

use crate::AgentRouter;
use async_trait::async_trait;
use serde_json::{Value, json};
use smaller_talk_application::{
    DiagnosticEvent, DiagnosticLog, DiagnosticSources, ExecutionError, shorten,
};
use smaller_talk_domain::{ExecutionBinding, Provider};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::{process::Command, time::timeout};

const LOG_FILE: &str = "events.jsonl";
/// Each file is rotated at this size; three are kept.
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const DETAIL_CHARS: usize = 8_000;
const SESSION_TAIL_BYTES: u64 = 768 * 1024;
const SESSION_LINES: usize = 300;
const SESSION_STRING_CHARS: usize = 600;
const SESSION_ARRAY_ITEMS: usize = 40;

enum Write {
    Line(String),
    Flush(mpsc::Sender<()>),
}

pub struct LocalDiagnosticsConfig {
    /// Holds the log files; usually the app's data folder plus `diagnostics`.
    pub dir: PathBuf,
    /// Where saved zips go, such as `~/Downloads`.
    pub bundle_dir: PathBuf,
    pub app_version: String,
    /// `CLAUDE_CONFIG_DIR`, or `~/.claude`.
    pub claude_home: Option<PathBuf>,
    /// `CODEX_HOME`, or `~/.codex`.
    pub codex_home: Option<PathBuf>,
}

/// Appends events to `events.jsonl` on a background thread, rotating by size.
pub struct LocalDiagnostics {
    config: LocalDiagnosticsConfig,
    writer: mpsc::Sender<Write>,
    router: Arc<AgentRouter>,
}

impl LocalDiagnostics {
    pub fn new(config: LocalDiagnosticsConfig, router: Arc<AgentRouter>) -> Self {
        let (writer, lines) = mpsc::channel();
        let dir = config.dir.clone();
        std::thread::Builder::new()
            .name("diagnostics-log".into())
            .spawn(move || write_lines(&dir, lines))
            .expect("start the diagnostics log thread");
        Self {
            config,
            writer,
            router,
        }
    }
}

/// Waits, up to two seconds, for every line sent before it to reach the file.
fn flush(writer: &mpsc::Sender<Write>) {
    let (done, wait) = mpsc::channel();
    if writer.send(Write::Flush(done)).is_ok() {
        let _ = wait.recv_timeout(Duration::from_secs(2));
    }
}

impl DiagnosticLog for LocalDiagnostics {
    fn record(&self, event: &DiagnosticEvent) {
        let mut event = event.clone();
        event.detail = event.detail.map(|d| shorten(&d, DETAIL_CHARS));
        let _ = self
            .writer
            .send(Write::Line(format!("{}\n", event.to_json())));
    }
}

fn write_lines(dir: &Path, lines: mpsc::Receiver<Write>) {
    let _ = fs::create_dir_all(dir);
    let path = dir.join(LOG_FILE);
    let open = || {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
    };
    let mut file = open();
    let mut size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    for write in lines {
        match write {
            Write::Line(line) => {
                if size > 0 && size + line.len() as u64 > FILE_LIMIT {
                    drop(file.take());
                    rotate(dir);
                    file = open();
                    size = 0;
                }
                if let Some(file) = &mut file
                    && file.write_all(line.as_bytes()).is_ok()
                {
                    size += line.len() as u64;
                }
            }
            Write::Flush(done) => {
                if let Some(file) = &mut file {
                    let _ = file.flush();
                }
                let _ = done.send(());
            }
        }
    }
}

fn rotate(dir: &Path) {
    let _ = fs::remove_file(dir.join("events.2.jsonl"));
    let _ = fs::rename(dir.join("events.1.jsonl"), dir.join("events.2.jsonl"));
    let _ = fs::rename(dir.join(LOG_FILE), dir.join("events.1.jsonl"));
}

fn read_events(dir: &Path) -> Vec<Value> {
    ["events.2.jsonl", "events.1.jsonl", LOG_FILE]
        .iter()
        .filter_map(|name| fs::read_to_string(dir.join(name)).ok())
        .flat_map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect::<Vec<Value>>()
        })
        .collect()
}

#[async_trait]
impl DiagnosticSources for LocalDiagnostics {
    async fn recorded_events(&self) -> Result<Vec<Value>, ExecutionError> {
        let dir = self.config.dir.clone();
        let writer = self.writer.clone();
        tokio::task::spawn_blocking(move || {
            flush(&writer);
            read_events(&dir)
        })
        .await
        .map_err(|e| ExecutionError::with_source("Could not read the diagnostics log", e))
    }

    async fn provider_session(
        &self,
        binding: &ExecutionBinding,
    ) -> Result<Option<Vec<Value>>, ExecutionError> {
        let id = binding.native_session_id.clone();
        // Session IDs come from provider output; never let one walk out of its folder.
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Ok(None);
        }
        let file = match Provider::from_key(&binding.adapter_key) {
            Some(Provider::Claude) => self
                .config
                .claude_home
                .as_ref()
                .and_then(|home| find_claude_session(home, &id)),
            Some(Provider::Codex) => self
                .config
                .codex_home
                .as_ref()
                .and_then(|home| find_codex_session(home, &id)),
            // These ACP adapters keep native session storage private to their CLI.
            Some(Provider::OpenCode | Provider::Gemini) | None => None,
        };
        let Some(file) = file else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || session_tail(&file).map(Some))
            .await
            .map_err(|e| ExecutionError::with_source("Could not read the provider session log", e))?
            .map_err(|e| ExecutionError::with_source("Could not read the provider session log", e))
    }

    async fn environment(&self) -> Value {
        let os = output("/usr/bin/sw_vers", &["-productVersion"]).await;
        let mut cli = serde_json::Map::new();
        for provider in smaller_talk_domain::PROVIDERS {
            let version = match self.router.executable_for(provider) {
                Ok(path) => output(&path, &["--version"]).await,
                Err(_) => None,
            };
            cli.insert(provider.label().to_owned(), json!(version));
        }
        json!({
            "app_version": self.config.app_version,
            "build_commit": env!("SMALLER_TALK_BUILD_COMMIT"),
            "macos": os,
            "arch": std::env::consts::ARCH,
            "cli_versions": cli,
        })
    }

    async fn save_bundle(
        &self,
        name: &str,
        files: Vec<(String, Vec<u8>)>,
    ) -> Result<PathBuf, ExecutionError> {
        let name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_'))
            .collect();
        let name = name.trim_matches('.').trim();
        if name.is_empty() {
            return Err(ExecutionError::new("The log bundle needs a name"));
        }
        let staging = self.config.dir.join("bundles").join(name);
        let zip = self.config.bundle_dir.join(format!("{name}.zip"));
        let error = |message: &'static str| move |e| ExecutionError::with_source(message, e);
        let _ = tokio::fs::remove_dir_all(&staging).await;
        tokio::fs::create_dir_all(&staging)
            .await
            .map_err(error("Could not prepare the log bundle"))?;
        for (file, bytes) in files {
            let file = Path::new(&file)
                .file_name()
                .ok_or_else(|| ExecutionError::new("A log bundle file has no name"))?;
            tokio::fs::write(staging.join(file), bytes)
                .await
                .map_err(error("Could not write the log bundle"))?;
        }
        tokio::fs::create_dir_all(&self.config.bundle_dir)
            .await
            .map_err(error("Could not create the folder for the log bundle"))?;
        let status = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(&staging)
            .arg(&zip)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(error("Could not zip the log bundle"));
        let _ = tokio::fs::remove_dir_all(&staging).await;
        if !status?.success() {
            return Err(ExecutionError::new("Could not zip the log bundle"));
        }
        Ok(zip)
    }
}

async fn output(program: impl AsRef<std::ffi::OsStr>, args: &[&str]) -> Option<String> {
    let output = timeout(
        Duration::from_secs(5),
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then(|| shorten(&text, 120))
}

/// Claude keeps each session at `projects/<encoded working folder>/<session>.jsonl`.
fn find_claude_session(home: &Path, id: &str) -> Option<PathBuf> {
    fs::read_dir(home.join("projects"))
        .ok()?
        .filter_map(Result::ok)
        .map(|project| project.path().join(format!("{id}.jsonl")))
        .find(|file| file.is_file())
}

/// Codex names each rollout `sessions/YYYY/MM/DD/rollout-<time>-<thread>.jsonl`.
fn find_codex_session(home: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("-{id}.jsonl");
    let mut stack = vec![
        (home.join("sessions"), 0),
        (home.join("archived_sessions"), 0),
    ];
    while let Some((dir, depth)) = stack.pop() {
        for entry in fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if path.is_dir() && depth < 3 {
                stack.push((path, depth + 1));
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&suffix))
            {
                return Some(path);
            }
        }
    }
    None
}

/// The last lines of a JSONL log, each with long strings and arrays cut down.
fn session_tail(file: &Path) -> std::io::Result<Vec<Value>> {
    let mut handle = File::open(file)?;
    let length = handle.metadata()?.len();
    let start = length.saturating_sub(SESSION_TAIL_BYTES);
    handle.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        // The first line was cut by the seek.
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(SESSION_LINES);
    Ok(lines
        .into_iter()
        .skip(skip)
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|mut value| {
            trim_value(&mut value);
            value
        })
        .collect())
}

fn trim_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = shorten(text, SESSION_STRING_CHARS),
        Value::Array(items) => {
            if items.len() > SESSION_ARRAY_ITEMS {
                let omitted = items.len() - SESSION_ARRAY_ITEMS;
                items.truncate(SESSION_ARRAY_ITEMS);
                items.push(json!(format!("[{omitted} more items omitted]")));
            }
            items.iter_mut().for_each(trim_value);
        }
        Value::Object(fields) => fields.values_mut().for_each(trim_value),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_three_files_and_reads_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let (writer, lines) = mpsc::channel();
        let path = dir.path().to_owned();
        let thread = std::thread::spawn(move || write_lines(&path, lines));
        let line = |n: usize| format!("{}\n", json!({"n": n, "pad": "x".repeat(1_000_000)}));
        for n in 0..14 {
            writer.send(Write::Line(line(n))).unwrap();
        }
        drop(writer);
        thread.join().unwrap();
        let numbers: Vec<_> = read_events(dir.path())
            .iter()
            .map(|e| e["n"].as_u64().unwrap())
            .collect();
        // Four 1 MB lines fit in each 4 MiB file, so lines 0–3 rotated out.
        assert_eq!(numbers, (4..14).collect::<Vec<_>>());
        assert!(!dir.path().join("events.3.jsonl").exists());
    }

    #[test]
    fn session_tail_drops_the_partial_first_line_and_shortens_text() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        let mut text = String::new();
        for n in 0..2_000 {
            text.push_str(&format!(
                "{}\n",
                json!({"n": n, "message": "y".repeat(1_000), "items": (0..60).collect::<Vec<_>>()})
            ));
        }
        fs::write(&file, text).unwrap();
        let tail = session_tail(&file).unwrap();
        assert_eq!(tail.len(), SESSION_LINES);
        assert_eq!(tail.last().unwrap()["n"], 1_999);
        let message = tail[0]["message"].as_str().unwrap();
        assert!(message.contains("characters omitted"));
        assert_eq!(
            tail[0]["items"].as_array().unwrap().len(),
            SESSION_ARRAY_ITEMS + 1
        );
    }

    #[tokio::test]
    async fn recorded_events_are_readable_and_bundles_are_real_zips() {
        let dir = tempfile::tempdir().unwrap();
        let router = AgentRouter::new(
            crate::CodexAdapter::new("/nonexistent/codex"),
            crate::ClaudeAdapter::new("/nonexistent/claude"),
        );
        let diagnostics = LocalDiagnostics::new(
            LocalDiagnosticsConfig {
                dir: dir.path().join("diagnostics"),
                bundle_dir: dir.path().join("out"),
                app_version: "1.0.0".into(),
                claude_home: None,
                codex_home: None,
            },
            router,
        );
        diagnostics.record(
            &DiagnosticEvent::new("test", "written")
                .fact("n", 1)
                .detail("x".repeat(20_000)),
        );
        let events = diagnostics.recorded_events().await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["facts"]["n"], 1);
        assert!(events[0]["detail"].as_str().unwrap().len() < 10_000);
        let environment = diagnostics.environment().await;
        assert_eq!(environment["app_version"], "1.0.0");
        let commit = environment["build_commit"].as_str().unwrap();
        assert!(!commit.is_empty() && commit.chars().all(|c| c.is_ascii_alphanumeric()));

        let zip = diagnostics
            .save_bundle(
                "Smaller Talk logs 2026-12-02 10.00.00",
                vec![("report.md".into(), b"report".to_vec())],
            )
            .await
            .unwrap();
        assert_eq!(
            zip,
            dir.path()
                .join("out/Smaller Talk logs 2026-12-02 10.00.00.zip")
        );
        let listing = std::process::Command::new("/usr/bin/unzip")
            .arg("-l")
            .arg(&zip)
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout);
        assert!(listing.contains("Smaller Talk logs 2026-12-02 10.00.00/report.md"));
        assert!(
            !dir.path()
                .join("diagnostics/bundles/Smaller Talk logs 2026-12-02 10.00.00")
                .exists()
        );
    }

    #[test]
    fn provider_session_files_are_found_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        fs::create_dir_all(claude.join("projects/-Users-me-work")).unwrap();
        fs::write(claude.join("projects/-Users-me-work/abc-1.jsonl"), "{}\n").unwrap();
        assert!(find_claude_session(&claude, "abc-1").is_some());
        assert!(find_claude_session(&claude, "abc-2").is_none());
        let codex = dir.path().join("codex");
        let day = codex.join("sessions/2026/12/01");
        fs::create_dir_all(&day).unwrap();
        fs::write(
            day.join("rollout-2026-12-01T10-00-00-thread-9.jsonl"),
            "{}\n",
        )
        .unwrap();
        assert!(find_codex_session(&codex, "thread-9").is_some());
        assert!(find_codex_session(&codex, "thread").is_none());
    }
}
