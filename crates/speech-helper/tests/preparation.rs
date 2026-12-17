//! What gets spoken for a reply, checked without a model or any audio.
#![cfg(speech_native)]
use smaller_talk_domain::{Pronunciation, ReadAloudSettings};
use smaller_talk_speech_helper::prepared_text;

fn rules(settings: &ReadAloudSettings) -> Vec<Pronunciation> {
    settings.effective_pronunciations()
}

const REPLY: &str = "# Result\n\nSee [the guide](https://example.com/secret-path) and `getHTTPStatus` for 4096 items.\n\n```rust\nlet secretword = 1;\n```\n\n| Name | Count |\n| --- | --- |\n| alpha | 12 |\n\n~~~\ntildesecret\n~~~\n\nThe API is done.\n\n```\nunclosedsecret";

#[test]
fn code_is_announced_once_per_block_and_never_spoken() {
    let spoken = prepared_text(REPLY, false, &rules(&ReadAloudSettings::default()));
    assert_eq!(spoken.matches("Code block.").count(), 3, "{spoken}");
    for secret in ["secretword", "tildesecret", "unclosedsecret", "rust"] {
        assert!(!spoken.contains(secret), "{secret} leaked: {spoken}");
    }
}

#[test]
fn links_tables_identifiers_and_numbers_read_naturally() {
    let spoken = prepared_text(REPLY, false, &rules(&ReadAloudSettings::default()));
    assert!(spoken.contains("the guide"), "{spoken}");
    assert!(!spoken.contains("example.com"), "{spoken}");
    assert!(spoken.contains("get aitch tee tee pee Status"), "{spoken}");
    assert!(spoken.contains("4096"), "{spoken}");
    assert!(spoken.contains("Table."), "{spoken}");
    assert!(spoken.contains("Name: alpha. Count: 12."), "{spoken}");
    assert!(spoken.contains("ay, pee, eye is done"), "{spoken}");
}

#[test]
fn digit_mode_spells_numbers_out() {
    let spoken = prepared_text(
        "Port 4096 and 2.5.",
        true,
        &rules(&ReadAloudSettings::default()),
    );
    assert!(spoken.contains("four, zero, nine, six"), "{spoken}");
    assert!(spoken.contains("two point five"), "{spoken}");
}

#[test]
fn overrides_are_literal_and_removing_one_restores_the_built_in() {
    let custom = ReadAloudSettings::default()
        .with_pronunciation("API", "a p i", false)
        .unwrap()
        .with_pronunciation("C++ (x)", "see plus plus", false)
        .unwrap()
        .with_pronunciation(".*", "wildcard", false)
        .unwrap();
    let spoken = prepared_text(
        "The API and C++ (x) use .* here. Also APIs.",
        false,
        &rules(&custom),
    );
    assert!(
        spoken.contains("The a p i and see plus plus use wildcard here"),
        "{spoken}"
    );
    assert!(spoken.contains("APIs"), "a term is matched whole: {spoken}");
    let restored = custom.without_pronunciation("API");
    assert!(prepared_text("The API", false, &rules(&restored)).contains("ay, pee, eye"));
}

#[test]
fn a_longer_or_quoted_or_unclosed_fence_hides_exactly_its_code() {
    let rules = rules(&ReadAloudSettings::default());
    // A four-backtick fence is not closed by a three-backtick line.
    let spoken = prepared_text(
        "Before.\n\n````md\ninner one\n```\ninner two\n````\n\nAfter prose.",
        false,
        &rules,
    );
    assert_eq!(spoken.matches("Code block.").count(), 1, "{spoken}");
    assert!(!spoken.contains("inner"), "{spoken}");
    assert!(
        spoken.contains("Before.") && spoken.contains("After prose."),
        "{spoken}"
    );
    // A tilde fence is not closed by backticks, and a short closer does not close a long one.
    let spoken = prepared_text(
        "~~~~\nhidden\n```\n~~~\nstill hidden\n~~~~\n\nBack.",
        false,
        &rules,
    );
    assert_eq!(spoken.matches("Code block.").count(), 1, "{spoken}");
    assert!(!spoken.contains("hidden"), "{spoken}");
    assert!(spoken.contains("Back."), "{spoken}");
    // A closer may not carry text, so this stays inside the code.
    let spoken = prepared_text(
        "```\nhidden\n``` trailing\nalso hidden\n```\nDone.",
        false,
        &rules,
    );
    assert_eq!(spoken.matches("Code block.").count(), 1, "{spoken}");
    assert!(
        !spoken.contains("hidden") && !spoken.contains("trailing"),
        "{spoken}"
    );
    assert!(spoken.contains("Done."), "{spoken}");
    // A fence inside a quote is a fence.
    let spoken = prepared_text(
        "> ```\n> quotedsecret\n> ```\n\nAfter quote.",
        false,
        &rules,
    );
    assert_eq!(spoken.matches("Code block.").count(), 1, "{spoken}");
    assert!(!spoken.contains("quotedsecret"), "{spoken}");
    assert!(spoken.contains("After quote."), "{spoken}");
    // An unclosed fence hides the rest.
    let spoken = prepared_text("Intro.\n\n~~~\nrest hidden", false, &rules);
    assert_eq!(spoken.matches("Code block.").count(), 1, "{spoken}");
    assert!(
        spoken.contains("Intro.") && !spoken.contains("hidden"),
        "{spoken}"
    );
    // Backticks on one line are inline code, not a fence.
    let spoken = prepared_text("Use ```x``` here.\n\nNext.", false, &rules);
    assert!(!spoken.contains("Code block."), "{spoken}");
    assert!(spoken.contains("Next."), "{spoken}");
}

#[test]
fn fences_inside_fences_quotes_and_lists_are_one_announcement_with_prose_kept() {
    let rules = rules(&ReadAloudSettings::default());
    for text in [
        "Before\n```md\n> ```\nSECRET\n```\nAfter",
        "Before\n\n- ```rust\n  SECRET\n  ```\n\nAfter",
        "Before\n\n> ```\n> SECRET\n> ```\n\nAfter",
    ] {
        let spoken = prepared_text(text, false, &rules);
        assert_eq!(
            spoken.matches("Code block.").count(),
            1,
            "{text:?} -> {spoken}"
        );
        assert!(!spoken.contains("SECRET"), "{text:?} -> {spoken}");
        assert!(
            spoken.contains("Before") && spoken.contains("After"),
            "{text:?} -> {spoken}"
        );
    }
}
