//! Agent processes still running, parked or in a turn, so quitting can ask each to stop.

use smaller_talk_application::{DiagnosticEvent, ExecutionError};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};
use tokio::{io::AsyncReadExt, process::Child};

#[derive(Clone, Default)]
pub(crate) struct LiveProcesses(Arc<Mutex<HashSet<u32>>>);

impl LiveProcesses {
    /// Track the process while draining its stderr. Timestamp the exit at EOF.
    pub(crate) fn watch(
        &self,
        child: &mut Child,
        spawned: DiagnosticEvent,
    ) -> Result<(), ExecutionError> {
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| ExecutionError::new("Provider stderr is unavailable"))?;
        let pid = child.id();
        let tracking = pid.map(|id| self.track(id));
        let (source, chat) = (spawned.source, spawned.chat);
        spawned.fact("pid", pid).record();
        tokio::spawn(async move {
            let _tracking = tracking;
            let text = read_stderr(stderr).await;
            let mut ended = DiagnosticEvent::new(source, "process_ended")
                .fact("pid", pid)
                .fact("stderr_bytes", text.len());
            ended.chat = chat;
            if !text.trim().is_empty() {
                ended = ended.detail(text);
            }
            ended.record();
        });
        Ok(())
    }

    fn track(&self, pid: u32) -> ProcessTracking {
        self.0.lock().expect("live processes").insert(pid);
        ProcessTracking {
            live: self.clone(),
            pid,
        }
    }

    /// Nothing else ends them as the app quits: a process with background work does not end
    /// when its input closes, and a killed one leaves that work running.
    pub(crate) fn ask_all_to_stop(&self) {
        for pid in self.0.lock().expect("live processes").iter() {
            ask_to_stop(*pid);
        }
    }
}

/// Forgets the process when dropped, once it has ended.
struct ProcessTracking {
    live: LiveProcesses,
    pid: u32,
}

impl Drop for ProcessTracking {
    fn drop(&mut self) {
        self.live
            .0
            .lock()
            .expect("live processes")
            .remove(&self.pid);
    }
}

/// SIGTERM: Claude and Codex both stop the commands they started, then exit.
pub(crate) fn ask_to_stop(pid: u32) {
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
}

const STDERR_LIMIT: usize = 16 * 1024;

async fn read_stderr(mut stderr: impl tokio::io::AsyncRead + Unpin) -> String {
    let mut retained = Vec::new();
    let mut buffer = [0; 4096];
    // Keep the pipe open and drain to EOF even after the diagnostic prefix is full.
    while let Ok(count) = stderr.read(&mut buffer).await {
        if count == 0 {
            break;
        }
        let keep = count.min(STDERR_LIMIT - retained.len());
        retained.extend_from_slice(&buffer[..keep]);
    }
    // Diagnostics can contain invalid UTF-8, or the limit can split a character.
    let mut output = String::from_utf8_lossy(&retained).into_owned();
    output.truncate(output.floor_char_boundary(STDERR_LIMIT));
    output
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn stderr_is_drained_past_the_retention_limit_without_breaking_the_child() {
        let mut child = tokio::process::Command::new("python3")
            .args([
                "-c",
                "import os; os.write(2, b'x' * (1024 * 1024)); print('finished')",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("start noisy subprocess");
        let stderr = child.stderr.take().expect("stderr pipe");
        let reader = tokio::spawn(super::read_stderr(stderr));
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(5), child.wait_with_output())
                .await
                .expect("child must not block on stderr")
                .expect("child output");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"finished\n");
        let diagnostics = reader.await.expect("stderr reader");
        assert_eq!(diagnostics.len(), super::STDERR_LIMIT);
        assert!(diagnostics.bytes().all(|byte| byte == b'x'));
    }

    #[tokio::test]
    async fn stderr_retention_tolerates_invalid_and_split_utf8() {
        let bytes = vec![0xff; super::STDERR_LIMIT + 10];
        let diagnostics = super::read_stderr(&bytes[..]).await;
        assert!(!diagnostics.is_empty());
        assert!(diagnostics.len() <= super::STDERR_LIMIT);
        let mut bytes = vec![b'x'; super::STDERR_LIMIT - 1];
        bytes.extend_from_slice("é".as_bytes());
        let diagnostics = super::read_stderr(&bytes[..]).await;
        assert!(diagnostics.len() <= super::STDERR_LIMIT);
    }
}
