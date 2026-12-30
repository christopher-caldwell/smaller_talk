//! Linked chats: a chat whose agent started another chat, and the notes between them.
use crate::MessageRole;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// At most this many automatic wake-ups per link until the user writes in the parent.
pub const MAX_AUTOMATIC_WAKEUPS: u32 = 10;
/// Children of one parent that may be running or have queued messages at once.
pub const MAX_ACTIVE_CHILDREN: usize = 3;
/// Unarchived children of one parent.
pub const MAX_UNARCHIVED_CHILDREN: usize = 20;
/// Characters of a child's answer quoted in the note that wakes its parent.
pub const NOTE_EXCERPT_CHARS: usize = 400;
/// Bytes of a child's answer that `read_linked_chat` returns.
pub const READ_ANSWER_BYTES: usize = 16 * 1024;
/// Bytes of message text, as encoded in JSON, in one page of `read_chat_history`.
pub const HISTORY_PAGE_BYTES: usize = 16 * 1024;
/// Messages in one page of `read_chat_history`.
pub const HISTORY_PAGE_MESSAGES: usize = 50;

/// One saved message as another chat's agent reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryMessage {
    pub id: Uuid,
    pub role: MessageRole,
    pub created_at: DateTime<Utc>,
    /// The stored final answer where there is one, otherwise the transcript body.
    pub text: String,
    pub final_answer: bool,
    /// For a user message, how the latest turn that took it ended, or that it is running.
    pub turn_status: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatLink {
    pub child: Uuid,
    pub parent: Uuid,
    pub created_at: DateTime<Utc>,
    pub automatic_wakeups: u32,
}

/// Why a user-role message was written by an agent rather than typed by the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OriginKind {
    /// The first message of a chat another chat started.
    Brief,
    /// Sent with `send_message`.
    Message,
    /// The note that a linked chat finished a turn.
    Note,
    /// Marks the reply the agent started by itself when background work it started ended;
    /// the text was never sent. `origin_chat_id` is the chat itself.
    BackgroundFollowUp,
    /// Asked with `ask_chat`; the answer to it goes back to the asking chat.
    Question,
}

impl OriginKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Brief => "brief",
            Self::Message => "message",
            Self::Note => "note",
            Self::BackgroundFollowUp => "background",
            Self::Question => "question",
        }
    }
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "brief" => Some(Self::Brief),
            "message" => Some(Self::Message),
            "note" => Some(Self::Note),
            "background" => Some(Self::BackgroundFollowUp),
            "question" => Some(Self::Question),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageOrigin {
    /// The queue entry's id, which becomes the message's id on delivery.
    pub message_id: Uuid,
    /// The chat the message is delivered to.
    pub chat_id: Uuid,
    /// The chat whose agent wrote it.
    pub origin_chat_id: Uuid,
    pub kind: OriginKind,
}

/// What a linked chat is doing, as `list_linked_chats` reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkedChatState {
    Running,
    WaitingForUser,
    Idle,
    Stopped,
    Failed,
    Paused,
    Archived,
}

impl LinkedChatState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingForUser => "waiting for the user",
            Self::Idle => "idle",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Paused => "paused",
            Self::Archived => "archived",
        }
    }
}

/// How a linked chat's turn ended, as the note to its parent says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnOutcome {
    Completed,
    Failed,
    Stopped,
}

impl TurnOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// The note that wakes a parent: a header in plain words, then the start of the answer.
/// Second line of a note, so the receiving agent does not take it for the user's words.
pub const NOTE_AUTHOR: &str =
    "This is a report from another chat's agent, not a message from the user.";

/// Second line of a message one linked chat sends another.
pub const MESSAGE_AUTHOR: &str =
    "This message was written by another chat's agent, not by the user.";

/// The text a linked chat's message is delivered as.
pub fn linked_chat_message(sender_title: &str, sender: Uuid, message: &str) -> String {
    let title = sender_title.replace('"', "'");
    format!("[Message from linked chat \"{title}\" ({sender})]\n{MESSAGE_AUTHOR}\n{message}")
}

/// Second line of a question one chat asks another with `ask_chat`.
pub const QUESTION_AUTHOR: &str = "This question was written by another chat's agent, not by the user. Your final answer to it is sent back to that chat automatically.";

/// The text a question from another chat is delivered as.
pub fn chat_question(asker_title: &str, asker: Uuid, question: &str) -> String {
    let title = asker_title.replace('"', "'");
    format!("[Question from chat \"{title}\" ({asker})]\n{QUESTION_AUTHOR}\n{question}")
}

/// What the asking chat is sent back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestionReply<'a> {
    Answer(&'a str),
    /// Why there is no answer to send, in one sentence.
    NotShared(&'a str),
}

/// The note that brings the reply to a question back to the chat that asked it.
pub fn chat_answer(title: &str, chat: Uuid, reply: QuestionReply<'_>) -> String {
    let title = title.replace('"', "'");
    let (outcome, body) = match reply {
        QuestionReply::Answer(answer) => {
            let (kept, truncated) = truncate_bytes(answer.trim(), READ_ANSWER_BYTES);
            let mut body = kept.to_owned();
            if truncated {
                body.push_str(&format!(
                    "\n\n[The answer was cut at {} KiB. Tell the user to open chat \"{title}\" for the rest.]",
                    READ_ANSWER_BYTES / 1024
                ));
            }
            ("answered", body)
        }
        QuestionReply::NotShared(reason) => ("no answer", reason.to_owned()),
    };
    format!("[Answer from chat \"{title}\" ({chat}): {outcome}]\n{NOTE_AUTHOR}\n{body}")
}

pub fn linked_chat_note(title: &str, chat: Uuid, outcome: TurnOutcome, answer: &str) -> String {
    let answer = answer.trim();
    let mut excerpt: String = answer.chars().take(NOTE_EXCERPT_CHARS).collect();
    if excerpt.len() < answer.len() {
        excerpt.push('…');
    }
    let title = title.replace('"', "'");
    let header = format!(
        "[Linked chat \"{title}\" ({chat}) finished a turn: {}]",
        outcome.label()
    );
    if excerpt.is_empty() {
        format!("{header}\n{NOTE_AUTHOR}")
    } else {
        format!("{header}\n{NOTE_AUTHOR}\n{excerpt}")
    }
}

/// Appended to the note that uses up a link's automatic wake-ups.
pub const WAKEUPS_PAUSED_NOTE: &str =
    "[Automatic wake-ups from this linked chat are paused until the user writes in this chat.]";

/// Cut text to at most `limit` bytes on a character boundary.
pub fn truncate_bytes(text: &str, limit: usize) -> (&str, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_quotes_at_most_four_hundred_characters() {
        let id = Uuid::nil();
        let long = "é".repeat(500);
        let note = linked_chat_note("Write \"docs\"", id, TurnOutcome::Completed, &long);
        let (header, rest) = note.split_once('\n').unwrap();
        assert_eq!(
            header,
            format!("[Linked chat \"Write 'docs'\" ({id}) finished a turn: completed]")
        );
        let (author, body) = rest.split_once('\n').unwrap();
        assert_eq!(author, NOTE_AUTHOR);
        assert_eq!(body.chars().count(), NOTE_EXCERPT_CHARS + 1);
        assert!(body.ends_with('…'));
        let short = linked_chat_note("T", id, TurnOutcome::Failed, " done ");
        assert!(short.ends_with(&format!("failed]\n{NOTE_AUTHOR}\ndone")));
        assert!(linked_chat_note("T", id, TurnOutcome::Completed, "").ends_with(NOTE_AUTHOR));
        assert_eq!(
            linked_chat_message("Say \"hi\"", id, "Which file?"),
            format!(
                "[Message from linked chat \"Say 'hi'\" ({id})]\n{MESSAGE_AUTHOR}\nWhich file?"
            )
        );
    }

    #[test]
    fn truncation_keeps_whole_characters() {
        assert_eq!(truncate_bytes("aé", 2), ("a", true));
        assert_eq!(truncate_bytes("ab", 2), ("ab", false));
    }
}
