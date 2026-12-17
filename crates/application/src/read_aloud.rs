//! Read aloud: one reading at a time, driven by commands and by the events a speech engine
//! reports back. The engine and model downloads are outer capabilities; this module owns the
//! session identity and what the owner may see and do in each state.
use serde::{Deserialize, Serialize};
use smaller_talk_domain::Pronunciation;
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

/// What to say and how. The text is a snapshot of the displayed reply.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Voice {
    pub model_dir: PathBuf,
    pub speaker: u32,
    pub speed_percent: u32,
    pub digit_by_digit: bool,
    /// Every term to respell, built-in and custom.
    pub pronunciations: Vec<Pronunciation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadRequest {
    pub session: u64,
    pub text: String,
    pub voice: Voice,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreviewRequest {
    pub id: u64,
    pub text: String,
    /// A sample is prepared like a reply (numbers, pronunciations); a draft spoken form is not.
    pub prepare_as_reply: bool,
    pub voice: Voice,
}

/// Commands never block. The engine reports back with [`EngineEvent`]s tagged by session.
pub trait SpeechEngine: Send + Sync {
    fn read(&self, request: ReadRequest);
    fn pause(&self, session: u64);
    fn resume(&self, session: u64);
    fn seek(&self, session: u64, seconds: f64);
    fn stop(&self, session: u64);
    fn preview(&self, request: PreviewRequest);
    fn stop_preview(&self, id: u64);
    /// Release the loaded model; the next reading or preview loads it again.
    fn unload(&self);
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EngineEvent {
    /// Audio is playing, for the first time or after waiting for more.
    Playing {
        session: u64,
    },
    /// Playback caught up with generation and waits for more audio.
    Buffering {
        session: u64,
    },
    Progress {
        session: u64,
        position: f64,
        generated: f64,
        generation_done: bool,
    },
    Finished {
        session: u64,
    },
    Failed {
        session: u64,
        message: String,
    },
    PreviewFinished {
        id: u64,
    },
    PreviewFailed {
        id: u64,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayerState {
    Idle,
    Preparing,
    Playing,
    Paused,
    Finished,
    Error,
}

/// The reply being read.
#[derive(Clone, Debug)]
pub struct Reading {
    pub session: u64,
    pub chat_id: Uuid,
    pub message_id: Uuid,
    pub position: f64,
    pub generated: f64,
    pub generation_done: bool,
    /// Waiting for more generated audio.
    pub buffering: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewState {
    Idle,
    Playing,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewRefused {
    /// A reading is playing; pause it first so it is never talked over.
    PauseFirst,
}

pub struct ReadAloudPlayer {
    engine: Arc<dyn SpeechEngine>,
    next: u64,
    state: PlayerState,
    reading: Option<Reading>,
    preview_id: u64,
    preview: PreviewState,
    preview_error: Option<String>,
}

impl ReadAloudPlayer {
    pub fn new(engine: Arc<dyn SpeechEngine>) -> Self {
        Self {
            engine,
            next: 0,
            state: PlayerState::Idle,
            reading: None,
            preview_id: 0,
            preview: PreviewState::Idle,
            preview_error: None,
        }
    }

    pub fn state(&self) -> PlayerState {
        self.state
    }
    pub fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref()
    }
    pub fn preview_state(&self) -> PreviewState {
        self.preview
    }
    pub fn preview_error(&self) -> Option<&str> {
        self.preview_error.as_deref()
    }
    /// A reading holds the model while it prepares, plays, pauses or waits.
    pub fn is_using_model(&self) -> bool {
        matches!(
            self.state,
            PlayerState::Preparing | PlayerState::Playing | PlayerState::Paused
        ) || self.preview == PreviewState::Playing
    }

    /// Begin a new reading, silencing and abandoning any earlier one.
    pub fn start(&mut self, chat_id: Uuid, message_id: Uuid, text: String, voice: Voice) -> u64 {
        self.silence();
        self.next += 1;
        let session = self.next;
        self.state = PlayerState::Preparing;
        self.reading = Some(Reading {
            session,
            chat_id,
            message_id,
            position: 0.0,
            generated: 0.0,
            generation_done: false,
            buffering: false,
            error: None,
        });
        self.engine.read(ReadRequest {
            session,
            text,
            voice,
        });
        session
    }

    pub fn pause(&mut self) {
        if let Some(reading) = &self.reading
            && matches!(self.state, PlayerState::Preparing | PlayerState::Playing)
        {
            self.engine.pause(reading.session);
            self.state = PlayerState::Paused;
        }
    }

    pub fn resume(&mut self) {
        let Some((session, generated)) = self.reading.as_ref().map(|r| (r.session, r.generated))
        else {
            return;
        };
        if self.state != PlayerState::Paused {
            return;
        }
        self.stop_preview();
        self.engine.resume(session);
        self.state = if generated == 0.0 {
            PlayerState::Preparing
        } else {
            PlayerState::Playing
        };
    }

    /// Move within the audio generated so far. A paused reading stays paused.
    pub fn seek(&mut self, seconds: f64) {
        let Some(reading) = &mut self.reading else {
            return;
        };
        if !matches!(self.state, PlayerState::Playing | PlayerState::Paused) {
            return;
        }
        let target = seconds.clamp(0.0, reading.generated);
        reading.position = target;
        self.engine.seek(reading.session, target);
    }

    /// Stop at once, whatever the state. Late events from this session are ignored.
    pub fn stop(&mut self) {
        self.silence();
        self.state = PlayerState::Idle;
        self.reading = None;
    }

    /// Say a sample, or a draft spoken form, without disturbing a paused reading.
    pub fn preview(
        &mut self,
        text: String,
        prepare_as_reply: bool,
        voice: Voice,
    ) -> Result<(), PreviewRefused> {
        if matches!(self.state, PlayerState::Preparing | PlayerState::Playing) {
            return Err(PreviewRefused::PauseFirst);
        }
        self.stop_preview();
        self.next += 1;
        self.preview_id = self.next;
        self.preview = PreviewState::Playing;
        self.preview_error = None;
        self.engine.preview(PreviewRequest {
            id: self.preview_id,
            text,
            prepare_as_reply,
            voice,
        });
        Ok(())
    }

    pub fn stop_preview(&mut self) {
        if self.preview == PreviewState::Playing {
            self.engine.stop_preview(self.preview_id);
        }
        self.preview = PreviewState::Idle;
        self.preview_error = None;
    }

    /// Apply one engine report. Anything from a replaced or stopped session is ignored.
    pub fn handle(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::PreviewFinished { id } if id == self.preview_id => {
                self.preview = PreviewState::Idle;
            }
            EngineEvent::PreviewFailed { id, message } if id == self.preview_id => {
                self.preview = PreviewState::Failed;
                self.preview_error = Some(message);
            }
            EngineEvent::PreviewFinished { .. } | EngineEvent::PreviewFailed { .. } => {}
            EngineEvent::Playing { session } => {
                if let Some(reading) = self.current(session) {
                    reading.buffering = false;
                    if self.state == PlayerState::Preparing {
                        self.state = PlayerState::Playing;
                    }
                }
            }
            EngineEvent::Buffering { session } => {
                if let Some(reading) = self.current(session) {
                    reading.buffering = true;
                }
            }
            EngineEvent::Progress {
                session,
                position,
                generated,
                generation_done,
            } => {
                if let Some(reading) = self.current(session) {
                    reading.generated = reading.generated.max(generated);
                    reading.position = position.clamp(0.0, reading.generated);
                    reading.generation_done = generation_done;
                }
            }
            EngineEvent::Finished { session } => {
                if let Some(reading) = self.current(session) {
                    reading.position = reading.generated;
                    reading.generation_done = true;
                    reading.buffering = false;
                    self.state = PlayerState::Finished;
                }
            }
            EngineEvent::Failed { session, message } => {
                if let Some(reading) = self.current(session) {
                    reading.error = Some(message);
                    self.state = PlayerState::Error;
                }
            }
        }
    }

    fn current(&mut self, session: u64) -> Option<&mut Reading> {
        self.reading.as_mut().filter(|r| r.session == session)
    }

    fn silence(&mut self) {
        self.stop_preview();
        if let Some(reading) = &self.reading {
            self.engine.stop(reading.session);
        }
    }
}

impl Drop for ReadAloudPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("Another model download is already running.")]
    Busy,
    #[error("{0}")]
    Failed(String),
}

/// Local speech models. Installing is the only operation that touches the network, and only
/// when the owner clicks Download.
pub trait SpeechModelStore: Send + Sync {
    /// The directory of a usable installed model, or None if it is missing or damaged.
    fn directory(&self, id: &str) -> Option<PathBuf>;
    /// A partial install can still be removed or repaired.
    fn has_files(&self, id: &str) -> bool {
        self.directory(id).is_some()
    }
    /// Blocking. Total bytes is zero during the optional engine download.
    fn install(&self, id: &str, progress: &dyn Fn(u64, u64)) -> Result<(), ModelError>;
    /// Delete the app-owned copy. Callers stop and unload the engine first.
    fn remove(&self, id: &str) -> Result<(), ModelError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);
    impl Recorder {
        fn log(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }
    impl SpeechEngine for Recorder {
        fn read(&self, r: ReadRequest) {
            self.0.lock().unwrap().push(format!("read {}", r.session));
        }
        fn pause(&self, s: u64) {
            self.0.lock().unwrap().push(format!("pause {s}"));
        }
        fn resume(&self, s: u64) {
            self.0.lock().unwrap().push(format!("resume {s}"));
        }
        fn seek(&self, s: u64, at: f64) {
            self.0.lock().unwrap().push(format!("seek {s} {at}"));
        }
        fn stop(&self, s: u64) {
            self.0.lock().unwrap().push(format!("stop {s}"));
        }
        fn preview(&self, r: PreviewRequest) {
            self.0.lock().unwrap().push(format!("preview {}", r.id));
        }
        fn stop_preview(&self, id: u64) {
            self.0.lock().unwrap().push(format!("stop_preview {id}"));
        }
        fn unload(&self) {
            self.0.lock().unwrap().push("unload".into());
        }
    }

    fn voice() -> Voice {
        Voice {
            model_dir: "/model".into(),
            speaker: 3,
            speed_percent: 100,
            digit_by_digit: false,
            pronunciations: Vec::new(),
        }
    }
    fn player() -> (Arc<Recorder>, ReadAloudPlayer) {
        let engine = Arc::new(Recorder::default());
        (engine.clone(), ReadAloudPlayer::new(engine))
    }
    fn start(p: &mut ReadAloudPlayer) -> u64 {
        p.start(Uuid::new_v4(), Uuid::new_v4(), "Hello".into(), voice())
    }
    fn progress(session: u64, position: f64, generated: f64, done: bool) -> EngineEvent {
        EngineEvent::Progress {
            session,
            position,
            generated,
            generation_done: done,
        }
    }

    #[test]
    fn stop_during_preparation_silences_and_ignores_late_audio() {
        let (engine, mut p) = player();
        let a = start(&mut p);
        assert_eq!(p.state(), PlayerState::Preparing);
        p.stop();
        assert_eq!(p.state(), PlayerState::Idle);
        assert_eq!(engine.log(), [format!("read {a}"), format!("stop {a}")]);
        p.handle(EngineEvent::Playing { session: a });
        p.handle(progress(a, 1.0, 2.0, false));
        p.handle(EngineEvent::Finished { session: a });
        assert_eq!(p.state(), PlayerState::Idle);
        assert!(p.reading().is_none());
    }

    #[test]
    fn a_new_reading_replaces_the_old_one_and_ignores_its_late_events() {
        let (engine, mut p) = player();
        let a = start(&mut p);
        p.handle(EngineEvent::Playing { session: a });
        let b = start(&mut p);
        assert_ne!(a, b);
        assert_eq!(engine.log().last().unwrap(), &format!("read {b}"));
        assert!(engine.log().contains(&format!("stop {a}")));
        p.handle(progress(a, 3.0, 4.0, true));
        p.handle(EngineEvent::Finished { session: a });
        p.handle(EngineEvent::Failed {
            session: a,
            message: "late".into(),
        });
        assert_eq!(p.state(), PlayerState::Preparing);
        assert_eq!(p.reading().unwrap().generated, 0.0);
        p.handle(EngineEvent::Playing { session: b });
        assert_eq!(p.state(), PlayerState::Playing);
    }

    #[test]
    fn pause_seek_and_resume_stay_within_generated_audio() {
        let (engine, mut p) = player();
        let a = start(&mut p);
        p.handle(EngineEvent::Playing { session: a });
        p.handle(progress(a, 1.0, 5.0, false));
        p.pause();
        assert_eq!(p.state(), PlayerState::Paused);
        p.seek(99.0);
        assert_eq!(p.reading().unwrap().position, 5.0);
        p.seek(-3.0);
        assert_eq!(p.reading().unwrap().position, 0.0);
        assert_eq!(p.state(), PlayerState::Paused);
        // Generation keeps growing while paused, and the position is not disturbed.
        p.handle(progress(a, 0.0, 8.0, false));
        assert_eq!(p.reading().unwrap().generated, 8.0);
        p.resume();
        assert_eq!(p.state(), PlayerState::Playing);
        let log = engine.log();
        assert!(log.contains(&format!("seek {a} 5")) && log.contains(&format!("seek {a} 0")));
        assert_eq!(log.last().unwrap(), &format!("resume {a}"));
    }

    #[test]
    fn running_out_of_audio_is_not_the_end() {
        let (_, mut p) = player();
        let a = start(&mut p);
        p.handle(EngineEvent::Playing { session: a });
        p.handle(progress(a, 4.0, 4.0, false));
        p.handle(EngineEvent::Buffering { session: a });
        assert_eq!(p.state(), PlayerState::Playing);
        assert!(p.reading().unwrap().buffering);
        p.handle(progress(a, 4.0, 7.0, false));
        p.handle(EngineEvent::Playing { session: a });
        assert!(!p.reading().unwrap().buffering);
        p.handle(progress(a, 7.0, 7.0, true));
        assert_eq!(p.state(), PlayerState::Playing);
        p.handle(EngineEvent::Finished { session: a });
        assert_eq!(p.state(), PlayerState::Finished);
        assert_eq!(p.reading().unwrap().position, 7.0);
    }

    #[test]
    fn a_failure_is_visible_and_a_fresh_click_recovers() {
        let (_, mut p) = player();
        let a = start(&mut p);
        p.handle(EngineEvent::Failed {
            session: a,
            message: "no sound output".into(),
        });
        assert_eq!(p.state(), PlayerState::Error);
        assert_eq!(
            p.reading().unwrap().error.as_deref(),
            Some("no sound output")
        );
        let b = start(&mut p);
        p.handle(EngineEvent::Playing { session: b });
        assert_eq!(p.state(), PlayerState::Playing);
    }

    #[test]
    fn previews_wait_for_pause_and_leave_the_paused_position_alone() {
        let (engine, mut p) = player();
        let a = start(&mut p);
        p.handle(EngineEvent::Playing { session: a });
        p.handle(progress(a, 2.0, 6.0, false));
        assert_eq!(
            p.preview("x".into(), false, voice()),
            Err(PreviewRefused::PauseFirst)
        );
        p.pause();
        assert!(p.preview("x".into(), false, voice()).is_ok());
        assert_eq!(p.preview_state(), PreviewState::Playing);
        let id = p.next;
        p.handle(EngineEvent::PreviewFinished { id });
        assert_eq!(p.preview_state(), PreviewState::Idle);
        assert_eq!(
            (p.state(), p.reading().unwrap().position),
            (PlayerState::Paused, 2.0)
        );
        // It never resumes by itself.
        assert!(!engine.log().iter().any(|l| l.starts_with("resume")));
        // A preview that fails is shown, and a stale one is ignored.
        p.preview("y".into(), true, voice()).unwrap();
        p.handle(EngineEvent::PreviewFailed {
            id: id + 99,
            message: "stale".into(),
        });
        assert_eq!(p.preview_state(), PreviewState::Playing);
        let id = p.next;
        p.handle(EngineEvent::PreviewFailed {
            id,
            message: "bad".into(),
        });
        assert_eq!(
            (p.preview_state(), p.preview_error()),
            (PreviewState::Failed, Some("bad"))
        );
    }

    #[test]
    fn pausing_while_preparing_holds_the_start_and_resuming_silences_a_preview() {
        let (engine, mut p) = player();
        let a = start(&mut p);
        p.pause();
        p.handle(EngineEvent::Playing { session: a });
        assert_eq!(p.state(), PlayerState::Paused);
        p.preview("x".into(), false, voice()).unwrap();
        p.resume();
        assert!(engine.log().iter().any(|l| l.starts_with("stop_preview")));
        assert_eq!(p.preview_state(), PreviewState::Idle);
    }
}
