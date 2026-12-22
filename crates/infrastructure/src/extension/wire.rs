//! The newline-delimited JSON the host and an extension exchange over the child's stdio.
//!
//! Extension to host, one object per line:
//! `{"type":"request","id":"q1","kind":"question","author":"Ann","text":"Which?"}`
//! `{"type":"ack","id":"q1"}`
//!
//! Host to extension:
//! `{"type":"hello","protocol":1}` once at start, then
//! `{"type":"answer","id":"q1","text":"Blue"}` until the extension acknowledges it.

use serde_json::{Value, json};
use smaller_talk_application::OutboundAnswer;
use smaller_talk_domain::{IncomingRequest, RequestKind, valid_id};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub const PROTOCOL: u32 = 1;
/// The longest line read. A longer one is skipped to its newline and counted as invalid.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub enum Inbound {
    Request(IncomingRequest),
    Ack(String),
}

pub fn parse_line(line: &[u8]) -> Result<Inbound, &'static str> {
    let value: Value = serde_json::from_slice(line).map_err(|_| "not a JSON object")?;
    let object = value.as_object().ok_or("not a JSON object")?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .ok_or("a required field is missing or not a string")
    };
    match text("type")? {
        "request" => {
            let kind = RequestKind::from_key(text("kind")?).ok_or("unknown request kind")?;
            let mut request =
                IncomingRequest::new(text("id")?, kind, text("author")?, text("text")?)?;
            if ["thread", "destination", "thread_title"]
                .iter()
                .any(|key| object.contains_key(*key))
            {
                let key = text("thread")?;
                if !valid_id(key) || key == "inbox" {
                    return Err("invalid thread");
                }
                let destination = match text("destination")? {
                    "new" => None,
                    id => Some(uuid::Uuid::parse_str(id).map_err(|_| "invalid destination")?),
                };
                let title = if object.contains_key("thread_title") {
                    text("thread_title")?.trim()
                } else {
                    &request.author
                };
                if title.is_empty()
                    || title.chars().count() > 80
                    || title.chars().any(char::is_control)
                {
                    return Err("invalid thread title");
                }
                request.thread = Some(smaller_talk_domain::ExtensionThread {
                    key: key.into(),
                    destination,
                    title: title.into(),
                });
            }
            Ok(Inbound::Request(request))
        }
        "ack" => {
            let id = text("id")?;
            if valid_id(id) {
                Ok(Inbound::Ack(id.to_owned()))
            } else {
                Err("the request id is empty, too long or not printable ASCII")
            }
        }
        _ => Err("unknown message type"),
    }
}

pub fn hello() -> String {
    format!("{}\n", json!({"type": "hello", "protocol": PROTOCOL}))
}

pub fn answer(answer: &OutboundAnswer) -> String {
    format!(
        "{}\n",
        json!({"type": "answer", "id": answer.id, "text": answer.text})
    )
}

#[derive(Debug, Eq, PartialEq)]
pub enum Line {
    Text,
    TooLong,
    Closed,
}

/// Read one line into `buffer` without letting it grow past [`MAX_LINE_BYTES`].
pub async fn read_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
) -> std::io::Result<Line> {
    buffer.clear();
    let mut too_long = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            // A partial last line is dropped: the extension did not finish sending it.
            return Ok(Line::Closed);
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let part = &chunk[..end.unwrap_or(chunk.len())];
        if !too_long {
            if buffer.len() + part.len() > MAX_LINE_BYTES {
                too_long = true;
                buffer.clear();
            } else {
                buffer.extend_from_slice(part);
            }
        }
        let used = end.map_or(chunk.len(), |end| end + 1);
        reader.consume(used);
        if end.is_some() {
            return Ok(if too_long { Line::TooLong } else { Line::Text });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_lines_and_rejects_the_rest() {
        let ok = |line: &str| parse_line(line.as_bytes());
        assert_eq!(
            ok(r#"{"type":"request","id":"q1","kind":"question","author":"Ann","text":"Which?"}"#),
            Ok(Inbound::Request(
                IncomingRequest::new("q1", RequestKind::Question, "Ann", "Which?").unwrap()
            ))
        );
        assert_eq!(
            ok(r#"{"type":"ack","id":"q1"}"#),
            Ok(Inbound::Ack("q1".into()))
        );
        let routed = r#"{"type":"request","id":"e","kind":"event","author":"A","text":"t","thread":"a","destination":"new"}"#;
        let Ok(Inbound::Request(msg)) = ok(routed) else {
            panic!("expected thread");
        };
        assert_eq!(msg.thread.unwrap().key, "a");
        for invalid in [
            routed.replace("new", "unknown"),
            routed.replace("thread", "other"),
            routed.replace("destination", "other"),
            routed.replace(r#""a""#, r#""inbox""#),
        ] {
            assert!(ok(&invalid).is_err());
        }
        // Extra fields do not control the binding.
        assert!(
            ok(r#"{"type":"request","id":"e","kind":"event","author":"A","text":"t","chat":"x"}"#)
                .is_ok()
        );
        for bad in [
            "",
            "[]",
            "not json",
            r#"{"type":"nope"}"#,
            r#"{"type":"ack"}"#,
            r#"{"type":"ack","id":"a b"}"#,
            r#"{"type":"request","id":"q","kind":"order","author":"A","text":"t"}"#,
            r#"{"type":"request","id":"q","kind":"event","author":"A","text":7}"#,
            r#"{"type":"request","id":"q","kind":"event","author":"A","text":""}"#,
        ] {
            assert!(ok(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn host_lines_are_single_line_json() {
        let line = answer(&OutboundAnswer {
            id: "q1".into(),
            text: "two\nlines".into(),
        });
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            value,
            json!({"type": "answer", "id": "q1", "text": "two\nlines"})
        );
        assert_eq!(hello().matches('\n').count(), 1);
    }

    #[tokio::test]
    async fn long_lines_are_skipped_and_the_next_line_is_read() {
        let mut data = vec![b'x'; MAX_LINE_BYTES + 10];
        data.extend_from_slice(b"\nshort\npartial");
        let mut reader = tokio::io::BufReader::with_capacity(128, &data[..]);
        let mut buffer = Vec::new();
        assert_eq!(
            read_line(&mut reader, &mut buffer).await.unwrap(),
            Line::TooLong
        );
        assert_eq!(
            read_line(&mut reader, &mut buffer).await.unwrap(),
            Line::Text
        );
        assert_eq!(buffer, b"short");
        assert_eq!(
            read_line(&mut reader, &mut buffer).await.unwrap(),
            Line::Closed
        );
    }
}
