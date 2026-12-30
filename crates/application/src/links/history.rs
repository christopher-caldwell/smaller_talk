//! Reading all of another chat's messages, one bounded page at a time.
//!
//! Messages are saved in `(created_at, id)` order within a chat, so a cursor that names a
//! message stays good while the chat grows. A message too long for one page is continued
//! from the byte where the page ended.
use super::*;

/// One message, or the part of it that fits in a page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    /// The message, with `text` holding only this page's part.
    pub message: HistoryMessage,
    /// The byte of the whole text where this part starts.
    pub offset: usize,
    /// Whether this part reaches the end of the text.
    pub complete: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedChatHistory {
    pub id: Uuid,
    pub title: String,
    pub state: LinkedChatState,
    pub entries: Vec<HistoryEntry>,
    /// Where the next page starts; `None` when nothing is left.
    pub next_cursor: Option<String>,
}

const CURSOR_VERSION: &str = "h1";

/// Where the last page stopped: `offset` bytes into one message of one chat. The length and
/// source of the text guard the offset against the text changing between pages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cursor {
    chat: Uuid,
    created_at: DateTime<Utc>,
    message: Uuid,
    offset: usize,
    length: usize,
    final_answer: bool,
}

impl Cursor {
    fn encode(&self) -> String {
        format!(
            "{CURSOR_VERSION}.{}.{}.{}.{}.{}.{}",
            self.chat.simple(),
            self.created_at.timestamp_millis(),
            self.message.simple(),
            self.offset,
            self.length,
            u8::from(self.final_answer),
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        if parts.next()? != CURSOR_VERSION {
            return None;
        }
        let cursor = Cursor {
            chat: Uuid::parse_str(parts.next()?).ok()?,
            created_at: DateTime::from_timestamp_millis(parts.next()?.parse().ok()?)?,
            message: Uuid::parse_str(parts.next()?).ok()?,
            offset: parts.next()?.parse().ok()?,
            length: parts.next()?.parse().ok()?,
            final_answer: match parts.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
        };
        (parts.next().is_none() && cursor.offset <= cursor.length).then_some(cursor)
    }
}

fn bad_cursor() -> LinkedChatError {
    refused(
        "That is not a usable cursor for this chat. Pass next_cursor from its previous page unchanged, or omit it to start from the first message.",
    )
}

/// The bytes a character takes inside a JSON string, so a page of control characters or
/// quotes is no larger on the wire than any other.
fn encoded_bytes(character: char) -> usize {
    match character {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        '\0'..='\u{1f}' => 6,
        other => other.len_utf8(),
    }
}

/// The longest prefix of `text` within `budget` encoded bytes, in whole characters.
fn prefix(text: &str, budget: usize) -> (usize, usize) {
    let mut used = 0;
    for (index, character) in text.char_indices() {
        let cost = encoded_bytes(character);
        if used + cost > budget {
            return (index, used);
        }
        used += cost;
    }
    (text.len(), used)
}

/// Fill one page from `messages`, the first of them from byte `offset`. A message that would
/// fit in a page of its own is moved to the next page whole; a longer one is split.
fn page(
    chat: Uuid,
    messages: Vec<HistoryMessage>,
    mut offset: usize,
) -> (Vec<HistoryEntry>, Option<String>) {
    let mut entries: Vec<HistoryEntry> = Vec::new();
    let mut budget = HISTORY_PAGE_BYTES;
    // The position after the last entry.
    let mut reached = None;
    for mut message in messages {
        let length = message.text.len();
        let rest = &message.text[offset..];
        let (end, used) = prefix(rest, budget);
        let complete = end == rest.len();
        let fits_alone = || prefix(rest, HISTORY_PAGE_BYTES).0 == rest.len();
        if entries.len() == HISTORY_PAGE_MESSAGES
            || (!entries.is_empty() && !complete && (end == 0 || fits_alone()))
        {
            return (entries, reached.map(|cursor: Cursor| cursor.encode()));
        }
        let cursor = Cursor {
            chat,
            created_at: message.created_at,
            message: message.id,
            offset: offset + end,
            length,
            final_answer: message.final_answer,
        };
        message.text = rest[..end].to_owned();
        entries.push(HistoryEntry {
            message,
            offset,
            complete,
        });
        if !complete {
            return (entries, Some(cursor.encode()));
        }
        reached = Some(cursor);
        budget -= used;
        offset = 0;
    }
    // The query returns one more message than a page holds, so running out means the end.
    (entries, None)
}

impl LinkedChatService {
    /// One page of another chat's messages, under the same rules as reading its latest
    /// answer: an unlinked chat needs the user's approval for every page.
    pub async fn read_history(
        &self,
        caller: Uuid,
        target: &str,
        cursor: Option<&str>,
    ) -> Result<LinkedChatHistory, LinkedChatError> {
        self.require_enabled().await?;
        let target = self.target_id(caller, target).await?;
        // Checked before the user is asked, so no card is shown for a call that must fail.
        let cursor = match cursor {
            None => None,
            Some(text) => Some(
                Cursor::decode(text)
                    .filter(|cursor| cursor.chat == target)
                    .ok_or_else(bad_cursor)?,
            ),
        };
        let share = Share {
            title: "Share another chat's message history?",
            source_label: "Share messages from",
            explanation: if cursor.is_none() {
                "This shares one page of that chat's history from its first message, including what you wrote there and what its agent answered. Each further page asks again. It does not link the chats."
            } else {
                "This shares the next page of that chat's history, including what you wrote there and what its agent answered. Each further page asks again. It does not link the chats."
            },
            declined: "The user declined to share the history.",
        };
        let chat = self.readable_chat(caller, target, share).await?;
        // One extra to know whether the page is the last, one for a finished cursor message.
        let mut messages = self
            .ports
            .store
            .history_from(
                target,
                cursor.map(|cursor| (cursor.created_at, cursor.message)),
                HISTORY_PAGE_MESSAGES + 2,
            )
            .await?;
        let mut offset = 0;
        if let Some(cursor) = cursor {
            let found = messages.first().filter(|message| {
                message.id == cursor.message
                    && message.created_at == cursor.created_at
                    && message.final_answer == cursor.final_answer
                    && message.text.len() == cursor.length
                    && message.text.is_char_boundary(cursor.offset)
            });
            if found.is_none() {
                return Err(bad_cursor());
            }
            if cursor.offset == cursor.length {
                messages.remove(0);
            } else {
                offset = cursor.offset;
            }
        }
        messages.truncate(HISTORY_PAGE_MESSAGES + 1);
        let (entries, next_cursor) = page(target, messages, offset);
        Ok(LinkedChatHistory {
            id: target,
            state: self.state(&chat).await?,
            title: chat.title,
            entries,
            next_cursor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(text: &str) -> HistoryMessage {
        HistoryMessage {
            id: Uuid::new_v4(),
            role: MessageRole::User,
            created_at: DateTime::from_timestamp_millis(1).unwrap(),
            text: text.into(),
            final_answer: false,
            turn_status: None,
        }
    }

    #[test]
    fn a_long_message_is_continued_without_losing_or_splitting_a_character() {
        for text in [
            format!("{}é🦀 end", "x".repeat(HISTORY_PAGE_BYTES - 1)),
            "é🦀\"\\\n\u{1}".repeat(5000),
        ] {
            let whole = message(&text);
            let (mut offset, mut read, mut pages) = (0, String::new(), 0);
            loop {
                let (entries, next) = page(Uuid::nil(), vec![whole.clone()], offset);
                let part = &entries[0];
                assert_eq!(part.offset, offset);
                let encoded = serde_json::to_string(&part.message.text).unwrap();
                assert!(encoded.len() - 2 <= HISTORY_PAGE_BYTES);
                read.push_str(&part.message.text);
                pages += 1;
                let Some(next) = next else {
                    assert!(part.complete);
                    break;
                };
                assert!(!part.complete);
                offset = Cursor::decode(&next).unwrap().offset;
            }
            assert!(pages > 1);
            assert_eq!(read, text);
        }
    }

    #[test]
    fn a_message_that_fits_a_page_is_not_split_and_the_count_is_bounded() {
        let first = message(&"a".repeat(HISTORY_PAGE_BYTES - 10));
        let (entries, next) = page(
            Uuid::nil(),
            vec![first.clone(), message(&"b".repeat(20))],
            0,
        );
        assert_eq!(entries.len(), 1);
        let cursor = Cursor::decode(&next.unwrap()).unwrap();
        assert_eq!((cursor.message, cursor.offset), (first.id, cursor.length));

        let many: Vec<_> = (0..=HISTORY_PAGE_MESSAGES).map(|_| message("")).collect();
        let (entries, next) = page(Uuid::nil(), many, 0);
        assert_eq!(entries.len(), HISTORY_PAGE_MESSAGES);
        assert!(next.is_some());
        assert_eq!(page(Uuid::nil(), vec![message("")], 0).1, None);
        assert_eq!(page(Uuid::nil(), Vec::new(), 0), (Vec::new(), None));
    }

    #[test]
    fn only_a_whole_well_formed_cursor_is_read() {
        let cursor = Cursor {
            chat: Uuid::new_v4(),
            created_at: DateTime::from_timestamp_millis(5).unwrap(),
            message: Uuid::new_v4(),
            offset: 2,
            length: 3,
            final_answer: true,
        };
        let text = cursor.encode();
        assert_eq!(Cursor::decode(&text), Some(cursor));
        for bad in [
            "",
            "h1",
            "nonsense",
            &text[..text.len() - 1],
            &format!("{text}.1"),
            &text.replacen("h1", "h2", 1),
            &text.replace(".2.3.", ".4.3."),
            &text.replace(".5.", ".99999999999999999999."),
        ] {
            assert_eq!(Cursor::decode(bad), None, "{bad}");
        }
    }
}
