//! What the views show for text the app or a provider wrote for someone else to read. Only the
//! display changes: the stored message and what is sent to an agent stay as written.
mod annotation;
pub use annotation::annotation_details;

use std::{
    borrow::Cow,
    ops::Range,
    path::{Component, Path},
};

use pulldown_cmark::{Event, Options, Parser, Tag};
use smaller_talk_domain::{MESSAGE_AUTHOR, NOTE_AUTHOR, OriginKind, QUESTION_AUTHOR};
use uuid::Uuid;

// Codex's inline visualization reference: U+E200 visualize U+E202 {"path":…} U+E201.
const VISUALIZE: &str = "\u{e200}visualize\u{e202}";
const MARKER_END: char = '\u{e201}';
/// The start of Codex's line saying that its browser work ended.
const BROWSER_COMPLETE: &str = "::browser-complete{title=\"";
/// The least of it that is hidden while the rest is missing. A saved reply can end in any
/// shorter start, such as `::b` or `::browser`, as its own words.
const BROWSER_PARTIAL: &str = "::browser-c";

/// Turn visualization references, which this app cannot draw, into something readable. Only
/// the displayed text changes; the stored message keeps the agent's payload. Code and raw
/// HTML are left as written.
pub fn readable_artifacts(source: &str) -> Cow<'_, str> {
    clean(source, false)
}

/// Project provider annotations into Markdown for assistant replies. Single-colon directives
/// may appear in prose, double-colon directives occupy a line. Keep examples literal.
pub fn readable_reply(source: &str) -> Cow<'_, str> {
    clean(source, true)
}

fn clean(source: &str, directives: bool) -> Cow<'_, str> {
    if !source.contains('\u{e200}')
        && !(directives
            && source.contains(':')
            && (source.contains('{') || source.contains(BROWSER_PARTIAL)))
    {
        return source.into();
    }
    let literal = literal_ranges(source);
    let is_literal = |at: usize| literal.iter().any(|range| range.contains(&at));
    let mut out = String::with_capacity(source.len());
    let mut offset = 0;
    let mut removed = false;
    for line in source.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let content = line.trim_start();
        let indent = line.len() - content.len();
        // Only the last line of a text can still be arriving.
        let open = !line.ends_with('\n');
        if directives && !is_literal(start + indent) && browser_directive(content.trim_end(), open)
        {
            // The line stays, empty, so what surrounds it does not join into one block.
            out.push_str(if open { "" } else { "\n" });
            removed = true;
            continue;
        }
        let mut done = 0;
        for (found, marker) in line.match_indices([':', '\u{e200}']) {
            if found < done || is_literal(start + found) {
                continue;
            }
            if marker == ":" {
                if directives
                    // Keep malformed completion records rejected by the existing parser literal.
                    && !line[found..].starts_with(BROWSER_COMPLETE)
                    && let Some((length, preview)) = annotation::render(line, found)
                {
                    out.push_str(&line[done..found]);
                    out.push_str(&preview);
                    done = found + length;
                }
                continue;
            }
            if !line[found..].starts_with(VISUALIZE) {
                continue;
            }
            out.push_str(&line[done..found]);
            let after = &line[found + VISUALIZE.len()..];
            match after.find(MARKER_END) {
                Some(end) => {
                    out.push_str(&visualization(&after[..end]));
                    done = found + VISUALIZE.len() + end + MARKER_END.len_utf8();
                }
                // Still streaming, or cut off.
                None => {
                    out.push_str("_Visualization…_");
                    done = if open { line.len() } else { line.len() - 1 };
                }
            }
        }
        let mut rest = &line[done..];
        // A marker whose own name has not finished arriving.
        if open
            && let Some(at) = rest.rfind('\u{e200}')
            && VISUALIZE.starts_with(&rest[at..])
            && !is_literal(start + done + at)
        {
            rest = &rest[..at];
        }
        out.push_str(rest);
    }
    if removed {
        out.truncate(out.trim_end().len());
        let blank = out.len() - out.trim_start_matches('\n').len();
        out.drain(..blank);
    }
    out.into()
}

/// Where the text is code or raw HTML, so that what looks like a marker there is an example.
fn literal_ranges(source: &str) -> Vec<Range<usize>> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    Parser::new_ext(source, options)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            matches!(
                event,
                Event::Start(
                    Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Link { .. } | Tag::Image { .. }
                ) | Event::Code(_)
                    | Event::InlineHtml(_)
            )
            .then_some(range)
        })
        .collect()
}

/// `::browser-complete{title="…"}`, or with `open` the start of one.
fn browser_directive(line: &str, open: bool) -> bool {
    // Whether `title` has a quote that would end it.
    let quoted = |title: &str| {
        let mut escaped = false;
        title.chars().any(|c| {
            let ends = c == '"' && !escaped;
            escaped = c == '\\' && !escaped;
            ends
        })
    };
    if let Some(rest) = line.strip_prefix(BROWSER_COMPLETE) {
        if let Some(title) = rest.strip_suffix("\"}") {
            return !quoted(title);
        }
        // A note's excerpt is cut with an ellipsis.
        let rest = rest.strip_suffix('…').unwrap_or(rest);
        return open && !quoted(rest.strip_suffix('"').unwrap_or(rest));
    }
    let line = line.strip_suffix('…').unwrap_or(line);
    open && line.starts_with(BROWSER_PARTIAL) && BROWSER_COMPLETE.starts_with(line)
}

/// A file link for an absolute HTML path. Following it goes through the file link prompt, which
/// shows the whole path and opens nothing unless asked.
fn visualization(payload: &str) -> String {
    let link = || {
        let value: serde_json::Value = serde_json::from_str(payload).ok()?;
        let path = Path::new(value.get("path")?.as_str()?);

        let html = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("html"));
        html.then(|| file_link(path, "Visualization")).flatten()
    };
    link().unwrap_or_else(|| "_Visualization unavailable here._".into())
}

fn file_link(path: &Path, label: &str) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let plain = path.is_absolute()
        && !path.components().any(|c| c == Component::ParentDir)
        && !path.to_string_lossy().chars().any(char::is_control);
    if !plain {
        return None;
    }
    let url = url::Url::from_file_path(path).ok()?;
    let name = escape_label(name);
    Some(format!("[{label}: {name}](<{url}>)"))
}

fn escape_label(name: &str) -> String {
    name.chars()
        .flat_map(|c| {
            let escape = "\\*_~`[]<>#|!&".contains(c).then_some('\\');
            escape.into_iter().chain([c])
        })
        .collect()
}

/// One part of a note: several children's notes can wait together in one message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteSection {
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
pub fn note_sections(kind: OriginKind, text: &str) -> Vec<NoteSection> {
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
        // A finish note or an answer quotes another agent's reply, directives and all.
        if kind == OriginKind::Note {
            section.body = readable_reply(&section.body).into_owned();
        }
    }
    if sections.is_empty() {
        sections.push(NoteSection {
            body: text.trim().to_owned(),
            ..Default::default()
        });
    }
    sections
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

/// One line for a queued message an agent wrote: who it is from and what they wrote, without
/// the lines meant for the receiving agent. The queued text itself is sent unchanged.
pub fn queued_preview(kind: OriginKind, text: &str) -> String {
    let parts: Vec<String> = note_sections(kind, text)
        .into_iter()
        .map(|section| {
            let body = section
                .body
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let Some(title) = section.title else {
                return body;
            };
            let lead = match (kind, section.outcome.as_deref()) {
                (OriginKind::Question, _) => format!("Question from {title}"),
                (_, Some("answered")) => format!("Answer from {title}"),
                (_, Some("no answer")) => format!("No answer from {title}"),
                (_, Some(outcome)) => format!("{title} {outcome}"),
                (_, None) => format!("Message from {title}"),
            };
            if body.is_empty() {
                lead
            } else {
                format!("{lead}: {body}")
            }
        })
        .collect();
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use smaller_talk_domain::{
        QuestionReply, TurnOutcome, WAKEUPS_PAUSED_NOTE, chat_answer, chat_question,
        linked_chat_message, linked_chat_note,
    };

    fn marker(payload: &str) -> String {
        format!("{VISUALIZE}{payload}{MARKER_END}")
    }

    fn done(title: &str) -> String {
        format!("::browser-complete{{title=\"{title}\"}}")
    }

    #[test]
    fn standalone_browser_directives_are_hidden_and_the_reply_stays() {
        let raw = format!(
            "{}\n\n{}\n{}\n\nThe page is ready.",
            done("Opened the page"),
            done("Searched \\\"docs\\\""),
            done("Checked results")
        );
        assert_eq!(readable_reply(&raw), "The page is ready.");
        assert_eq!(
            readable_reply(&format!("Before\n{}\nAfter", done("Did it"))),
            "Before\n\nAfter"
        );
        assert_eq!(readable_reply(&done("Did it")), "");
    }

    #[test]
    fn a_directive_still_arriving_never_shows() {
        let whole = format!("Checking.\n\n{}", done("Opened \\\"the\\\" page"));
        let start = "Checking.\n\n::browser-c".len();
        for end in (start..=whole.len()).filter(|i| whole.is_char_boundary(*i)) {
            assert_eq!(
                readable_reply(&whole[..end]),
                "Checking.",
                "{}",
                &whole[..end]
            );
        }
        // As a finish note's excerpt cuts it.
        assert_eq!(readable_reply("A\n\n::browser-complete{title=\"Ope…"), "A");
    }

    #[test]
    fn examples_quotes_and_malformed_directives_stay_as_written() {
        let d = done("Did it");
        for text in [
            format!("```\n{d}\n```"),
            format!("````md\n```\n{d}\n```\n````\n"),
            format!("~~~\n{d}"),
            format!("    {d}"),
            format!("- item\n\n  ```\n  {d}\n  ```"),
            format!("`{d}`"),
            format!("`a\n{d}\nb`"),
            format!("<pre>\n{d}\n</pre>"),
            format!("> {d}"),
            format!("Write {d} on its own line."),
            format!("{d} and more"),
            "::browser-complete{title=Done}".into(),
            "::browser-complete{title=\"a\" run=\"rm -rf\"}".into(),
            "::browser-complete{title=\"unfinished\n\nLater text.".into(),
            "std::mem and ::".into(),
            "The pseudo-element is\n::b".into(),
            "Type this:\n\n::browser".into(),
            "::browser-".into(),
            "::browser…".into(),
        ] {
            assert_eq!(readable_reply(&text), text);
        }
    }

    #[test]
    fn annotations_use_fields_across_unfamiliar_names_and_syntax() {
        for name in ["browser-other", "browser-", "future_v3", "event"] {
            let raw = format!("::{name}{{title:“Completed action”}}");
            assert_eq!(readable_reply(&raw), "_Completed action_");
            assert_eq!(readable_artifacts(&raw), raw);
        }
        let inline = r#"See :new{path='/work/example.pdf'} and :different{"status":"Ready"}."#;
        assert_eq!(
            readable_reply(inline),
            "See [PDF: example.pdf](<file:///work/example.pdf>) and _Ready_."
        );
        let raw = r#"::new-kind{url="https://example.org/docs" title="Docs"}"#;
        assert_eq!(
            readable_reply(raw),
            "[Docs · example.org](<https://example.org/docs>)"
        );
    }

    #[test]
    fn annotations_preserve_examples_and_reject_ambiguous_or_unsafe_input() {
        for raw in [
            r#"~~~
:example{title="Example"}
~~~"#,
            r#"[:example{title="Example"}](https://example.org)"#,
            r#"foo::Bar{title="Example"}"#,
            r#":a{url="javascript:alert(1)"}"#,
            r#":a{url="https://hidden@example.org"}"#,
            r#":a{title="one" title="two"}"#,
            r#":a{title="unclosed"#,
            r#":a{path="/work/../secret"}"#,
        ] {
            assert_eq!(readable_reply(raw), raw);
        }
    }

    #[test]
    fn visualization_references_in_code_stay_and_partial_names_are_hidden() {
        let m = marker(r#"{"path":"/a.html"}"#);
        for text in [
            format!("```\n{m}\n```\n"),
            format!("````\n```\n{m}\n````\n"),
            format!("Use `{m}` here"),
            format!("    {m}"),
        ] {
            assert_eq!(readable_artifacts(&text), text);
        }
        for end in (1..VISUALIZE.len()).filter(|i| VISUALIZE.is_char_boundary(*i)) {
            assert_eq!(readable_reply(&format!("A {}", &VISUALIZE[..end])), "A ");
        }
        // Without its private-use delimiters it is ordinary text.
        let typed = r#"visualize{"path":"/a.html"}"#;
        assert_eq!(readable_reply(typed), typed);
    }

    #[test]
    fn file_directives_preview_different_formats_only_in_reply_prose() {
        let pdf = r#":codex-file-citation{path="/Library/Application Support/a[1].pdf" purpose="source"}"#;
        let image = r#":codex-other{title="a } b" path="/tmp/x.png"}"#;
        let shown = readable_reply(&format!("See {pdf} and {image}.")).into_owned();
        assert_eq!(
            shown,
            r"See [PDF: a\[1\].pdf](<file:///Library/Application%20Support/a[1].pdf>) and [PNG: x.png](<file:///tmp/x.png>)."
        );
        assert_eq!(readable_artifacts(pdf), pdf);
        for raw in [
            format!("`{pdf}`"),
            format!("~~~\n{pdf}\n~~~"),
            pdf.replace("/Library", "../Library"),
            pdf.replace("/Library", "/../Library"),
            pdf.trim_end_matches('}').into(),
        ] {
            assert_eq!(readable_reply(&raw), raw);
        }
    }

    #[test]
    fn unsafe_or_broken_visualization_references_get_no_link() {
        for payload in [
            r#"{"path":"relative.html"}"#,
            r#"{"path":"/work/../secret.html"}"#,
            r#"{"path":"/bin/tool.command"}"#,
            r#"{"path":"https://example.com/x.html"}"#,
            r#"{"path":"/work/a\nb.html"}"#,
            r#"{"file":"/work/a.html"}"#,
            "not json",
        ] {
            let shown = readable_artifacts(&marker(payload)).into_owned();
            assert_eq!(shown, "_Visualization unavailable here._", "{payload}");
        }
        let partial = format!("A\n{VISUALIZE}{{\"path\":\"/wor");
        assert_eq!(readable_artifacts(&partial), "A\n_Visualization…_");
        assert!(matches!(readable_artifacts("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn queued_previews_name_the_sender_and_drop_the_lines_for_the_agent() {
        let id = Uuid::from_u128(9);
        let answer = chat_answer("Docs", id, QuestionReply::Answer("One\nfile."));
        assert_eq!(
            queued_preview(OriginKind::Note, &answer),
            "Answer from Docs: One file."
        );
        assert_eq!(
            queued_preview(
                OriginKind::Note,
                &chat_answer("Docs", id, QuestionReply::NotShared("It failed."))
            ),
            "No answer from Docs: It failed."
        );
        assert_eq!(
            queued_preview(
                OriginKind::Message,
                &linked_chat_message("Kid", id, "Which file?")
            ),
            "Message from Kid: Which file?"
        );
        assert_eq!(
            queued_preview(OriginKind::Question, &chat_question("B", id, "Why?")),
            "Question from B: Why?"
        );
        let merged = format!(
            "{}\n\n{}",
            linked_chat_note(
                "One",
                id,
                TurnOutcome::Completed,
                &format!("{}\n\nDone.", done("Did it"))
            ),
            linked_chat_note("Two", id, TurnOutcome::Failed, "")
        );
        assert_eq!(
            queued_preview(OriginKind::Note, &merged),
            "One completed: Done. · Two failed"
        );
    }

    #[test]
    fn a_question_and_its_answer_show_only_what_the_agents_wrote() {
        let id = Uuid::from_u128(5);
        let question = note_sections(OriginKind::Question, &chat_question("B", id, "Why?"));
        assert_eq!(question[0].title.as_deref(), Some("B"));
        assert_eq!(question[0].body, "Why?");
        let long = "x".repeat(smaller_talk_domain::READ_ANSWER_BYTES + 1);
        let answer = note_sections(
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
            note_sections(OriginKind::Note, &text),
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
        let parsed = note_sections(OriginKind::Note, &text);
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
        let parsed = note_sections(OriginKind::Message, &text);
        assert_eq!(parsed[0].title.as_deref(), Some("Kid"));
        assert_eq!(parsed[0].outcome, None);
        assert_eq!(parsed[0].body, "Which file?\n- a\n- b");
    }

    #[test]
    fn text_without_a_header_is_shown_unchanged() {
        for kind in [OriginKind::Note, OriginKind::Message, OriginKind::Brief] {
            let parsed = note_sections(kind, "Write a haiku.\n[Linked chat");
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].body, "Write a haiku.\n[Linked chat");
            assert_eq!(parsed[0].chat, None);
        }
        // A brief is never parsed, even if it looks like a note.
        let note = linked_chat_note("T", Uuid::nil(), TurnOutcome::Completed, "x");
        assert_eq!(note_sections(OriginKind::Brief, &note)[0].body, note);
    }
}
