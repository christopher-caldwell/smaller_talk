//! Finds fenced code blocks with a Markdown parser and replaces each with a one-line marker, so
//! the speech engine announces it once and never speaks its contents. Quotes, list items, fence
//! length and unclosed fences are the parser's concern, not ours.
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};

/// The marker the engine looks for. Any copy already in the text is removed first.
pub const MARKER: char = '\u{E000}';

pub fn mark_code_blocks(text: &str) -> String {
    let text = text.replace(MARKER, "");
    let mut ranges = Vec::new();
    for (event, range) in Parser::new_ext(&text, Options::empty()).into_offset_iter() {
        if matches!(
            event,
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_)))
        ) {
            ranges.push(range);
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for range in ranges {
        out.push_str(&text[at..range.start]);
        out.push(MARKER);
        // Keep the line break the block ended with, so what follows stays on its own line.
        if text[range.start..range.end].ends_with('\n') {
            out.push('\n');
        }
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(text: &str) -> usize {
        mark_code_blocks(text).matches(MARKER).count()
    }

    #[test]
    fn each_fenced_block_becomes_one_marker_whatever_it_is_nested_in() {
        for text in [
            "Before\n```md\n> ```\nSECRET\n```\nAfter",
            "Before\n\n- ```rust\n  SECRET\n  ```\n\nAfter",
            "Before\n\n> ```\n> SECRET\n> ```\n\nAfter",
            "Before\n\n````md\n```\nSECRET\n````\n\nAfter",
            "Before\n\n~~~\nSECRET\n~~~\n\nAfter",
            "Before\n\n```\nSECRET",
        ] {
            let out = mark_code_blocks(text);
            assert_eq!(marked(text), 1, "{text:?} -> {out:?}");
            assert!(!out.contains("SECRET"), "{text:?} -> {out:?}");
            assert!(out.contains("Before"), "{out:?}");
            if !text.ends_with("SECRET") {
                assert!(out.contains("After"), "{text:?} -> {out:?}");
            }
        }
    }

    #[test]
    fn inline_code_and_stray_markers_are_not_blocks() {
        assert_eq!(marked("Use ```x``` here."), 0);
        assert_eq!(marked("plain \u{E000} text"), 0);
    }
}
