//! Running one shell command the user chose from a reply, on a pseudo-terminal.

use std::{path::PathBuf, sync::Arc};
use tokio::sync::mpsc;

/// How much of a finished command's output is kept: the start and, mostly, the end.
pub const OUTPUT_LIMIT: usize = 32 * 1024;
const OUTPUT_HEAD: usize = 8 * 1024;
/// Room kept for the line that says what was left out.
const OMISSION_ROOM: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunRequest {
    pub command: String,
    pub folder: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunStatus {
    Exited(i32),
    Signaled(i32),
    /// The user, or the app, stopped it.
    Stopped,
    /// It never ran.
    Failed(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunEvent {
    Started,
    Output {
        /// The last lines of terminal text.
        tail: String,
        total_lines: usize,
        /// The terminal is reading whole lines, so an answer needs a newline.
        line_mode: bool,
    },
    Exited {
        status: RunStatus,
        /// All terminal text, capped by [`cap_output`].
        text: String,
    },
}

/// A key that a prompt or picker reads and that has no character of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalKey {
    Up,
    Down,
    Enter,
}

/// What a running command can be told.
pub trait RunControl: Send + Sync {
    /// Interrupt it, then kill its process group if it does not exit.
    fn stop(&self);
    /// Kill its process group before returning, for app quit and chat deletion.
    fn kill(&self);
    /// Type into its terminal.
    fn send_input(&self, bytes: Vec<u8>);
    /// Press a key, sending what the terminal's current mode calls for.
    fn press(&self, key: TerminalKey);
}

#[derive(Clone)]
pub struct RunHandle(Arc<dyn RunControl>);

impl RunHandle {
    pub fn new(control: Arc<dyn RunControl>) -> Self {
        Self(control)
    }
    pub fn stop(&self) {
        self.0.stop();
    }
    pub fn kill(&self) {
        self.0.kill();
    }
    pub fn send_input(&self, bytes: Vec<u8>) {
        self.0.send_input(bytes);
    }
    pub fn press(&self, key: TerminalKey) {
        self.0.press(key);
    }
}

pub trait CommandRunner: Send + Sync {
    /// Get ready to run, because the user may soon ask to. Safe to call repeatedly. Nothing
    /// is set up before this or the first [`start`](Self::start).
    fn prepare(&self);
    /// Start the command. Events arrive in order and end with one [`RunEvent::Exited`].
    /// Dropping the handle leaves the command running.
    fn start(&self, request: RunRequest, events: mpsc::UnboundedSender<RunEvent>) -> RunHandle;
}

/// Keep at most [`OUTPUT_LIMIT`] bytes: the first 8 KiB and the end, cut at line
/// boundaries, with a line between them saying how much is missing.
pub fn cap_output(text: &str) -> String {
    if text.len() <= OUTPUT_LIMIT {
        return text.to_owned();
    }
    let mut head_end = OUTPUT_HEAD;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    // A single line longer than a part is cut inside the line.
    let head_end = text[..head_end].rfind('\n').map_or(head_end, |i| i + 1);
    let mut tail_start = text.len() - (OUTPUT_LIMIT - OUTPUT_HEAD - OMISSION_ROOM);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if text.as_bytes()[tail_start - 1] != b'\n'
        && let Some(next) = text[tail_start..].find('\n')
        && tail_start + next + 1 < text.len()
    {
        tail_start += next + 1;
    }
    let omitted = &text[head_end..tail_start];
    let notice = if omitted.ends_with('\n') {
        format!("[{} lines omitted]", omitted.lines().count())
    } else {
        format!("[{} bytes omitted]", omitted.len())
    };
    let head = text[..head_end].trim_end_matches('\n');
    format!("{head}\n{notice}\n{}", &text[tail_start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_output_is_untouched() {
        assert_eq!(cap_output("one\ntwo"), "one\ntwo");
        let exact = "x".repeat(OUTPUT_LIMIT);
        assert_eq!(cap_output(&exact), exact);
    }

    #[test]
    fn long_output_keeps_whole_lines_from_both_ends_within_the_limit() {
        let text: String = (0..10_000).map(|i| format!("line {i:05}\n")).collect();
        let capped = cap_output(&text);
        assert!(capped.len() <= OUTPUT_LIMIT, "{}", capped.len());
        let lines: Vec<_> = capped.lines().collect();
        assert_eq!(lines[0], "line 00000");
        assert_eq!(*lines.last().unwrap(), "line 09999");
        let notice = lines.iter().position(|l| l.ends_with("omitted]")).unwrap();
        // Every kept line is complete, and the count covers exactly the gap.
        assert!(
            lines
                .iter()
                .enumerate()
                .all(|(i, l)| i == notice || l.len() == 10)
        );
        assert_eq!(
            lines[notice],
            format!("[{} lines omitted]", 10_000 - (lines.len() - 1))
        );
        assert!(lines[..notice].join("\n").len() <= OUTPUT_HEAD);
    }

    #[test]
    fn one_enormous_line_is_cut_on_character_boundaries() {
        let text = "é€🦀".repeat(20_000);
        let capped = cap_output(&text);
        assert!(capped.len() <= OUTPUT_LIMIT);
        assert!(capped.starts_with("é€🦀"));
        assert!(capped.ends_with("é€🦀"));
        assert!(capped.contains("bytes omitted]"));
    }
}
