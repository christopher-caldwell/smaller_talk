//! What gets spoken for a reply, checked without a model or any audio.
#![cfg(speech_native)]
use smaller_talk_domain::{Pronunciation, ReadAloudSettings};
use smaller_talk_speech::prepared_text;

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
