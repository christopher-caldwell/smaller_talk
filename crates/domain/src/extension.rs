//! Requests a user-configured local extension sends to its bound conversations.
//!
//! The wire format belongs to Infrastructure. These types hold what the host accepts, shows and
//! answers, with the limits that keep a misbehaving child bounded.

use chrono::{DateTime, Utc};
use uuid::Uuid;

pub const MAX_REQUEST_ID_BYTES: usize = 128;
pub const MAX_AUTHOR_CHARS: usize = 80;
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
/// Questions waiting for an answer from one extension.
pub const MAX_OPEN_QUESTIONS: usize = 100;
/// Requests kept per extension. Older events and resolved questions go first.
pub const MAX_KEPT_REQUESTS: usize = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestKind {
    /// Plain text to read. It has no reply.
    Event,
    /// Plain text with one freeform reply.
    Question,
}

impl RequestKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Question => "question",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "event" => Some(Self::Event),
            "question" => Some(Self::Question),
            _ => None,
        }
    }
}

/// Where a request stands. A question is resolved only when the extension acknowledges its answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestState {
    Event,
    Open,
    /// Answered here; the extension has not acknowledged it.
    Answered,
    Resolved,
}

/// A locally installed panel may pair with its extension to route requests within a project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionThread {
    pub key: String,
    /// None creates a new chat on first delivery. Redelivery reuses that same chat.
    pub destination: Option<Uuid>,
    pub title: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncomingRequest {
    pub thread: Option<ExtensionThread>,
    pub id: String,
    pub kind: RequestKind,
    pub author: String,
    pub text: String,
}

impl IncomingRequest {
    pub fn new(
        id: &str,
        kind: RequestKind,
        author: &str,
        text: &str,
    ) -> Result<Self, &'static str> {
        if !valid_id(id) {
            return Err("the request id is empty, too long or not printable ASCII");
        }
        let author = author.trim();
        if author.is_empty()
            || author.chars().count() > MAX_AUTHOR_CHARS
            || author.chars().any(char::is_control)
        {
            return Err("the author is empty, too long or has control characters");
        }
        Ok(Self {
            thread: None,
            id: id.to_owned(),
            kind,
            author: author.to_owned(),
            text: plain_text(text)?,
        })
    }
}

/// An id is opaque to the host: printable ASCII with no spaces.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_REQUEST_ID_BYTES && id.bytes().all(|b| b.is_ascii_graphic())
}

/// Plain text, not blank and within the limit. Newlines and tabs are the only control characters.
pub fn plain_text(text: &str) -> Result<String, &'static str> {
    if text.trim().is_empty() {
        return Err("the text is empty");
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err("the text is too long");
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("the text has control characters");
    }
    Ok(text.trim_end().to_owned())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionRequest {
    pub thread: Option<String>,
    pub extension: String,
    pub chat: Uuid,
    pub id: String,
    pub kind: RequestKind,
    pub author: String,
    pub text: String,
    pub received_at: DateTime<Utc>,
    pub answer: Option<String>,
    pub answered_at: Option<DateTime<Utc>>,
    pub resolved_at: Option<DateTime<Utc>>,
}

impl ExtensionRequest {
    pub fn state(&self) -> RequestState {
        match (self.kind, &self.answer, self.resolved_at) {
            (RequestKind::Event, ..) => RequestState::Event,
            (_, None, _) => RequestState::Open,
            (_, Some(_), None) => RequestState::Answered,
            (_, Some(_), Some(_)) => RequestState::Resolved,
        }
    }
}

/// The host's view of the child process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExtensionConnection {
    Starting,
    Connected,
    /// Not running; the host starts it again shortly.
    Disconnected,
    /// Not running, and not started again until the app restarts.
    Stopped(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_hold() {
        fn ok(id: &str, author: &str, text: &str) -> Result<IncomingRequest, &'static str> {
            IncomingRequest::new(id, RequestKind::Question, author, text)
        }
        assert!(ok("q-1", "Ann", "hello\nthere").is_ok());
        assert!(ok("", "Ann", "x").is_err());
        assert!(ok("has space", "Ann", "x").is_err());
        assert!(ok(&"i".repeat(129), "Ann", "x").is_err());
        assert!(ok("a", " ", "x").is_err());
        assert!(ok("a", "Ann", "  ").is_err());
        assert!(ok("a", "Ann", "esc\u{1b}[0m").is_err());
        assert!(ok("a", "Ann", &"x".repeat(MAX_TEXT_BYTES + 1)).is_err());
        assert!(ok("a", "Ann", &"x".repeat(MAX_TEXT_BYTES)).is_ok());
    }
}
