//! Messages an agent wrote into a chat: a linked chat's finish note, its message, or a brief.
//! Whether a message is one comes from its stored origin, never from its text; the text is
//! only parsed to take out the lines written for the agent, so the transcript can show the
//! header as a card instead.
pub(crate) use smaller_talk_application::note_sections as sections;
use uuid::Uuid;

/// The id a section after the first is shown and selected under, apart from every message's.
pub(crate) fn section_id(message: Uuid, index: usize) -> Uuid {
    if index == 0 {
        message
    } else {
        Uuid::from_u128(message.as_u128() ^ (0x6e6f_7465_u128 << 64 | index as u128))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_after_the_first_have_ids_of_their_own() {
        let message = Uuid::from_u128(42);
        assert_eq!(section_id(message, 0), message);
        assert_ne!(section_id(message, 1), message);
        assert_ne!(section_id(message, 1), section_id(message, 2));
    }
}
