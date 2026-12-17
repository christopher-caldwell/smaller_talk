//! Read aloud: the local speech models the app can install, and the owner's choices.
use serde::{Deserialize, Serialize};

/// A model the owner may download. Nothing here is fetched until they click Download.
#[derive(Debug, Eq, PartialEq)]
pub struct SpeechModelInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size_bytes: u64,
    /// Speakers this model can use, as (id inside the model, label).
    pub speakers: &'static [(u32, &'static str)],
}

pub const SPEECH_MODELS: [SpeechModelInfo; 1] = [SpeechModelInfo {
    id: "kokoro-multi-lang-v1_0",
    name: "Kokoro 82M",
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-multi-lang-v1_0.tar.bz2",
    sha256: "60703707bc05ccd48d60e1eb723f38b07d6e474795a0b6a588d7220400e0f7a4",
    size_bytes: 349_886_476,
    speakers: &[
        (3, "Heart"),
        (2, "Bella"),
        (6, "Nicole"),
        (16, "Michael"),
        (21, "Emma"),
    ],
}];

pub fn speech_model(id: &str) -> Option<&'static SpeechModelInfo> {
    SPEECH_MODELS.iter().find(|model| model.id == id)
}

pub const DEFAULT_SPEAKER: u32 = 3;
pub const SPEEDS: [u32; 5] = [80, 100, 115, 130, 150];
pub const MAX_TERM_CHARS: usize = 80;
pub const MAX_SPOKEN_CHARS: usize = 120;

/// Spoken forms the reader applies unless the owner overrides the term.
pub const BUILT_IN_PRONUNCIATIONS: &[(&str, &str)] = &[
    ("API", "ay, pee, eye"),
    ("HTTP", "aitch tee tee pee"),
    ("HTTPS", "aitch tee tee pee ess"),
    ("DNS", "dee en ess"),
    ("TCP", "tee see pee"),
    ("UDP", "you dee pee"),
    ("URL", "you are ell"),
    ("CPU", "see pee you"),
    ("GPU", "jee pee you"),
    ("TLS", "tee ell ess"),
    ("UUID", "you you eye dee"),
    ("SDK", "ess dee kay"),
    ("UTF", "you tee eff"),
    ("RPC", "are pee see"),
    ("CLI", "see ell eye"),
    ("JWT", "jay double you tee"),
    ("OAuth", "oh auth"),
    ("JSON", "Jason"),
    ("SQL", "sequel"),
    ("PostgreSQL", "post gress, cue ell"),
    ("ONNX", "Onyx"),
    ("macOS", "Mac oh ess"),
    ("IPv4", "eye pee version four"),
    ("IPv6", "eye pee version six"),
];

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Pronunciation {
    pub term: String,
    pub speak_as: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PronunciationError {
    EmptyTerm,
    EmptySpeakAs,
    TermTooLong,
    SpeakAsTooLong,
    Duplicate,
}
impl std::fmt::Display for PronunciationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::EmptyTerm => "Enter the term to change.",
            Self::EmptySpeakAs => "Enter how the term should sound.",
            Self::TermTooLong => "Terms can be up to 80 characters.",
            Self::SpeakAsTooLong => "A spoken form can be up to 120 characters.",
            Self::Duplicate => "That term already has a pronunciation.",
        })
    }
}
impl std::error::Error for PronunciationError {}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadAloudSettings {
    /// The installed model to speak with. None until the owner installs and selects one.
    pub model: Option<String>,
    pub speaker: u32,
    pub speed_percent: u32,
    pub digit_by_digit: bool,
    /// Terms the owner changed. Terms are matched literally, never as patterns.
    pub pronunciations: Vec<Pronunciation>,
}
impl Default for ReadAloudSettings {
    fn default() -> Self {
        Self {
            model: None,
            speaker: DEFAULT_SPEAKER,
            speed_percent: 100,
            digit_by_digit: false,
            pronunciations: Vec::new(),
        }
    }
}

impl ReadAloudSettings {
    /// Whether the saved choices could be used: known model and speaker, a listed speed.
    pub fn is_valid(&self) -> bool {
        let model_ok = self.model.as_deref().is_none_or(|id| {
            speech_model(id).is_some_and(|m| m.speakers.iter().any(|(s, _)| *s == self.speaker))
        });
        model_ok && SPEEDS.contains(&self.speed_percent) && self.validate().is_ok()
    }

    pub fn validate(&self) -> Result<(), PronunciationError> {
        let mut seen = std::collections::HashSet::new();
        for row in &self.pronunciations {
            check_pronunciation(&row.term, &row.speak_as)?;
            if !seen.insert(row.term.as_str()) {
                return Err(PronunciationError::Duplicate);
            }
        }
        Ok(())
    }

    /// Add a term, or change the spoken form of one already overridden when `replace` is set.
    pub fn with_pronunciation(
        &self,
        term: &str,
        speak_as: &str,
        replace: bool,
    ) -> Result<Self, PronunciationError> {
        let (term, speak_as) = (term.trim(), speak_as.trim());
        check_pronunciation(term, speak_as)?;
        let mut next = self.clone();
        match next.pronunciations.iter_mut().find(|row| row.term == term) {
            Some(row) if replace => row.speak_as = speak_as.into(),
            Some(_) => return Err(PronunciationError::Duplicate),
            None => next.pronunciations.push(Pronunciation {
                term: term.into(),
                speak_as: speak_as.into(),
            }),
        }
        Ok(next)
    }

    /// Dropping an override brings the built-in form back; a custom-only term disappears.
    pub fn without_pronunciation(&self, term: &str) -> Self {
        let mut next = self.clone();
        next.pronunciations.retain(|row| row.term != term);
        next
    }

    /// Every term the reader will apply, built-ins first unless overridden.
    pub fn effective_pronunciations(&self) -> Vec<Pronunciation> {
        let mut rows: Vec<Pronunciation> = BUILT_IN_PRONUNCIATIONS
            .iter()
            .map(|(term, speak_as)| Pronunciation {
                term: (*term).into(),
                speak_as: self
                    .pronunciations
                    .iter()
                    .find(|row| row.term == *term)
                    .map_or(*speak_as, |row| row.speak_as.as_str())
                    .into(),
            })
            .collect();
        rows.extend(
            self.pronunciations
                .iter()
                .filter(|row| !BUILT_IN_PRONUNCIATIONS.iter().any(|(t, _)| *t == row.term))
                .cloned(),
        );
        rows
    }
}

fn check_pronunciation(term: &str, speak_as: &str) -> Result<(), PronunciationError> {
    let (term, speak_as) = (term.trim(), speak_as.trim());
    if term.is_empty() {
        Err(PronunciationError::EmptyTerm)
    } else if speak_as.is_empty() {
        Err(PronunciationError::EmptySpeakAs)
    } else if term.chars().count() > MAX_TERM_CHARS {
        Err(PronunciationError::TermTooLong)
    } else if speak_as.chars().count() > MAX_SPOKEN_CHARS {
        Err(PronunciationError::SpeakAsTooLong)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_load_with_read_aloud_defaults() {
        let loaded: crate::AppSettings =
            serde_json::from_str(r#"{"automatic_shortening":false,"browser_enabled":true}"#)
                .unwrap();
        assert_eq!(loaded.read_aloud, ReadAloudSettings::default());
        assert!(loaded.browser_enabled && loaded.read_aloud.model.is_none());
    }

    #[test]
    fn overrides_trim_reject_bad_input_and_never_act_as_patterns() {
        let base = ReadAloudSettings::default();
        assert_eq!(
            base.with_pronunciation(" ", "x", false),
            Err(PronunciationError::EmptyTerm)
        );
        assert_eq!(
            base.with_pronunciation("a", "  ", false),
            Err(PronunciationError::EmptySpeakAs)
        );
        let once = base
            .with_pronunciation("  C++ (v2) ", " see plus plus ", false)
            .unwrap();
        assert_eq!(once.pronunciations[0].term, "C++ (v2)");
        assert_eq!(once.pronunciations[0].speak_as, "see plus plus");
        assert_eq!(
            once.with_pronunciation("C++ (v2)", "other", false),
            Err(PronunciationError::Duplicate)
        );
        let edited = once.with_pronunciation("C++ (v2)", "other", true).unwrap();
        assert_eq!(edited.pronunciations.len(), 1);
        assert_eq!(edited.pronunciations[0].speak_as, "other");
    }

    #[test]
    fn removing_an_override_restores_the_built_in_form() {
        let spoken = |s: &ReadAloudSettings| {
            s.effective_pronunciations()
                .into_iter()
                .find(|r| r.term == "API")
                .unwrap()
                .speak_as
        };
        let custom = ReadAloudSettings::default()
            .with_pronunciation("API", "a p i", false)
            .unwrap();
        assert_eq!(spoken(&custom), "a p i");
        assert_eq!(spoken(&custom.without_pronunciation("API")), "ay, pee, eye");
    }
}
