//! Messages an agent wrote into a chat: a linked chat's finish note, its message, or a brief.
//! Whether a message is one comes from its stored origin, never from its text; the text is
//! only parsed to take out the lines written for the agent, so the transcript can show the
//! header as a card instead.
use smaller_talk_domain::{MESSAGE_AUTHOR, NOTE_AUTHOR, OriginKind, QUESTION_AUTHOR};
use uuid::Uuid;

/// One part of a note: several children's notes can wait together in one message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NoteSection {
    /// The chat the header names, if the header could be read.
    pub chat: Option<Uuid>,
    pub title: Option<String>,
    /// How the turn ended, for a finish note: completed, failed or stopped.
    pub outcome: Option<String>,
    /// What the transcript shows: the excerpt or the message, as Markdown.
    pub body: String,
}

/// The sections of an agent-written message of `kind`. A text that does not start with a
/// header the app writes is one section with the text unchanged.
pub(crate) fn sections(kind: OriginKind, text: &str) -> Vec<NoteSection> {
    if kind == OriginKind::Brief {
        return vec![NoteSection {
            body: text.trim().to_owned(),
            ..Default::default()
        }];
    }
    let mut sections: Vec<NoteSection> = Vec::new();
    let mut fresh = false;
    for line in text.lines() {
        if let Some(section) = header(line) {
            sections.push(section);
            fresh = true;
            continue;
        }
        if fresh && [NOTE_AUTHOR, MESSAGE_AUTHOR, QUESTION_AUTHOR].contains(&line) {
            fresh = false;
            continue;
        }
        fresh = false;
        match sections.last_mut() {
            Some(section) => {
                section.body.push_str(line);
                section.body.push('\n');
            }
            None => {
                // No header first: show the whole text as it is.
                return vec![NoteSection {
                    body: text.trim().to_owned(),
                    ..Default::default()
                }];
            }
        }
    }
    for section in &mut sections {
        section.body = section.body.trim().to_owned();
    }
    if sections.is_empty() {
        sections.push(NoteSection {
            body: text.trim().to_owned(),
            ..Default::default()
        });
    }
    sections
}

/// The id a section after the first is shown and selected under, apart from every message's.
pub(crate) fn section_id(message: Uuid, index: usize) -> Uuid {
    if index == 0 {
        message
    } else {
        Uuid::from_u128(message.as_u128() ^ (0x6e6f_7465_u128 << 64 | index as u128))
    }
}

/// `[Linked chat "<title>" (<id>) finished a turn: <outcome>]`,
/// `[Answer from chat "<title>" (<id>): <outcome>]`,
/// `[Message from linked chat "<title>" (<id>)]` or `[Question from chat "<title>" (<id>)]`.
fn header(line: &str) -> Option<NoteSection> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    // Each header's start, and what comes between its chat id and its outcome.
    let (rest, before_outcome) = [
        ("Linked chat \"", Some(" finished a turn: ")),
        ("Answer from chat \"", Some(": ")),
        ("Message from linked chat \"", None),
        ("Question from chat \"", None),
    ]
    .into_iter()
    .find_map(|(start, before)| Some((inner.strip_prefix(start)?, before)))?;
    let (title, rest) = rest.split_once("\" (")?;
    let (id, rest) = rest.split_once(')')?;
    let chat = Uuid::parse_str(id).ok()?;
    let outcome = match before_outcome {
        Some(before) => Some(rest.strip_prefix(before)?.to_owned()),
        None if rest.is_empty() => None,
        None => return None,
    };
    Some(NoteSection {
        chat: Some(chat),
        title: Some(title.to_owned()),
        outcome,
        body: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use smaller_talk_domain::{
        QuestionReply, TurnOutcome, WAKEUPS_PAUSED_NOTE, chat_answer, chat_question,
        linked_chat_message, linked_chat_note,
    };

    #[test]
    fn a_question_and_its_answer_show_only_what_the_agents_wrote() {
        let id = Uuid::from_u128(5);
        let question = sections(OriginKind::Question, &chat_question("B", id, "Why?"));
        assert_eq!(question[0].title.as_deref(), Some("B"));
        assert_eq!(question[0].body, "Why?");
        let long = "x".repeat(smaller_talk_domain::READ_ANSWER_BYTES + 1);
        let answer = sections(
            OriginKind::Note,
            &chat_answer("A", id, QuestionReply::Answer(&long)),
        );
        assert_eq!(answer[0].title.as_deref(), Some("A"));
        assert_eq!(answer[0].outcome.as_deref(), Some("answered"));
        assert!(answer[0].body.ends_with("open chat \"A\" for the rest.]"));
    }

    #[test]
    fn a_note_shows_its_excerpt_without_the_lines_for_the_agent() {
        let id = Uuid::from_u128(7);
        let text = linked_chat_note("Write \"docs\"", id, TurnOutcome::Completed, "**Done.**");
        assert_eq!(
            sections(OriginKind::Note, &text),
            [NoteSection {
                chat: Some(id),
                title: Some("Write 'docs'".into()),
                outcome: Some("completed".into()),
                body: "**Done.**".into(),
            }]
        );
    }

    #[test]
    fn notes_that_waited_together_keep_one_header_each() {
        let (one, two) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let text = format!(
            "{}\n\n{}\n{WAKEUPS_PAUSED_NOTE}",
            linked_chat_note("One", one, TurnOutcome::Completed, "first\n\nsecond"),
            linked_chat_note("Two", two, TurnOutcome::Failed, "")
        );
        let parsed = sections(OriginKind::Note, &text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].chat, Some(one));
        assert_eq!(parsed[0].body, "first\n\nsecond");
        assert_eq!(parsed[1].outcome.as_deref(), Some("failed"));
        assert_eq!(parsed[1].body, WAKEUPS_PAUSED_NOTE);
    }

    #[test]
    fn a_message_shows_only_what_the_agent_wrote() {
        let id = Uuid::from_u128(3);
        let text = linked_chat_message("Kid", id, "Which file?\n- a\n- b");
        let parsed = sections(OriginKind::Message, &text);
        assert_eq!(parsed[0].title.as_deref(), Some("Kid"));
        assert_eq!(parsed[0].outcome, None);
        assert_eq!(parsed[0].body, "Which file?\n- a\n- b");
    }

    #[test]
    fn text_without_a_header_is_shown_unchanged() {
        for kind in [OriginKind::Note, OriginKind::Message, OriginKind::Brief] {
            let parsed = sections(kind, "Write a haiku.\n[Linked chat");
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].body, "Write a haiku.\n[Linked chat");
            assert_eq!(parsed[0].chat, None);
        }
        // A brief is never parsed, even if it looks like a note.
        let note = linked_chat_note("T", Uuid::nil(), TurnOutcome::Completed, "x");
        assert_eq!(sections(OriginKind::Brief, &note)[0].body, note);
    }

    #[test]
    fn sections_after_the_first_have_ids_of_their_own() {
        let message = Uuid::from_u128(42);
        assert_eq!(section_id(message, 0), message);
        assert_ne!(section_id(message, 1), message);
        assert_ne!(section_id(message, 1), section_id(message, 2));
    }
}
