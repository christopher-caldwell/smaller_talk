//! Safe wrapper over the Swift engine's C boundary (`swift/Engine.swift`).
//!
//! Ownership: Rust holds the opaque engine handle and a boxed event sink; Swift holds the
//! sink's address only as a callback context. Every string passed in is copied by Swift before
//! the call returns. `st_speech_free` does not return until no report is running or can start,
//! so the sink is freed strictly afterwards.
use smaller_talk_application::{EngineEvent, PreviewRequest, ReadRequest, SpeechEngine, Voice};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    sync::Arc,
};

type Sink = Box<dyn Fn(EngineEvent) + Send + Sync>;
type Callback = extern "C" fn(*mut c_void, u64, i32, f64, f64, *const c_char);

unsafe extern "C" {
    fn st_speech_new(callback: Callback, context: *mut c_void) -> *mut c_void;
    fn st_speech_free(engine: *mut c_void);
    fn st_speech_read(
        engine: *mut c_void,
        session: u64,
        text: *const c_char,
        directory: *const c_char,
        speaker: i32,
        speed: i32,
        digits: i32,
        pronunciations: *const c_char,
    );
    fn st_speech_pause(engine: *mut c_void, session: u64);
    fn st_speech_resume(engine: *mut c_void, session: u64);
    fn st_speech_seek(engine: *mut c_void, session: u64, seconds: f64);
    fn st_speech_stop(engine: *mut c_void, session: u64);
    fn st_speech_preview(
        engine: *mut c_void,
        id: u64,
        text: *const c_char,
        prepare_as_reply: i32,
        directory: *const c_char,
        speaker: i32,
        speed: i32,
        digits: i32,
        pronunciations: *const c_char,
    );
    fn st_speech_stop_preview(engine: *mut c_void, id: u64);
    fn st_speech_unload(engine: *mut c_void);
    fn st_speech_prepare(
        text: *const c_char,
        digits: i32,
        pronunciations: *const c_char,
    ) -> *mut c_char;
    fn st_speech_release(text: *mut c_char);
}

extern "C" fn deliver(
    context: *mut c_void,
    session: u64,
    kind: i32,
    a: f64,
    b: f64,
    message: *const c_char,
) {
    // SAFETY: `context` is the leaked `Box<Sink>` made in `NativeEngine::new`. It outlives every
    // callback because `Drop` frees it only after `st_speech_free` has quiesced reports.
    let sink = unsafe { &*(context as *const Sink) };
    let message = if message.is_null() {
        String::new()
    } else {
        // SAFETY: Swift passes a NUL-terminated string valid for the duration of this call.
        unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    };
    let event = match kind {
        1 => EngineEvent::Playing { session },
        2 => EngineEvent::Buffering { session },
        3 | 4 => EngineEvent::Progress {
            session,
            position: a,
            generated: b,
            generation_done: kind == 4,
        },
        5 => EngineEvent::Finished { session },
        6 => EngineEvent::Failed { session, message },
        7 => EngineEvent::PreviewFinished { id: session },
        8 => EngineEvent::PreviewFailed {
            id: session,
            message,
        },
        _ => return,
    };
    sink(event);
}

pub struct NativeEngine {
    handle: *mut c_void,
    sink: *mut Sink,
}

// SAFETY: the Swift engine serializes its own state on private queues, and the handle is only
// used through its C functions, which are callable from any thread.
unsafe impl Send for NativeEngine {}
unsafe impl Sync for NativeEngine {}

impl NativeEngine {
    /// Creates the engine without loading a model or touching audio.
    pub fn new(sink: Sink) -> Arc<Self> {
        let sink = Box::into_raw(Box::new(sink));
        // SAFETY: `deliver` matches the callback type and `sink` stays valid until `Drop`.
        let handle = unsafe { st_speech_new(deliver, sink.cast()) };
        Arc::new(Self { handle, sink })
    }
}

impl Drop for NativeEngine {
    fn drop(&mut self) {
        // SAFETY: returns only when no callback is running or can start; then the sink is ours.
        unsafe {
            st_speech_free(self.handle);
            drop(Box::from_raw(self.sink));
        }
    }
}

struct VoiceStrings {
    directory: CString,
    pronunciations: CString,
    speaker: i32,
    speed: i32,
    digits: i32,
}

fn c_string(text: &str) -> CString {
    // Interior NULs cannot be spoken; drop them rather than refuse the whole reading.
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

fn voice(voice: &Voice) -> VoiceStrings {
    let pairs: Vec<[&str; 2]> = voice
        .pronunciations
        .iter()
        .map(|p| [p.term.as_str(), p.speak_as.as_str()])
        .collect();
    VoiceStrings {
        directory: c_string(&voice.model_dir.to_string_lossy()),
        pronunciations: c_string(&serde_json::to_string(&pairs).unwrap_or_else(|_| "[]".into())),
        speaker: voice.speaker as i32,
        speed: voice.speed_percent as i32,
        digits: i32::from(voice.digit_by_digit),
    }
}

impl SpeechEngine for NativeEngine {
    fn read(&self, request: ReadRequest) {
        let v = voice(&request.voice);
        let text = c_string(&crate::code_blocks::mark_code_blocks(&request.text));
        // SAFETY: all pointers are valid NUL-terminated strings Swift copies before returning.
        unsafe {
            st_speech_read(
                self.handle,
                request.session,
                text.as_ptr(),
                v.directory.as_ptr(),
                v.speaker,
                v.speed,
                v.digits,
                v.pronunciations.as_ptr(),
            );
        }
    }
    fn pause(&self, session: u64) {
        // SAFETY: the handle is live for the lifetime of `self`.
        unsafe { st_speech_pause(self.handle, session) }
    }
    fn resume(&self, session: u64) {
        // SAFETY: as above.
        unsafe { st_speech_resume(self.handle, session) }
    }
    fn seek(&self, session: u64, seconds: f64) {
        // SAFETY: as above.
        unsafe { st_speech_seek(self.handle, session, seconds) }
    }
    fn stop(&self, session: u64) {
        // SAFETY: as above.
        unsafe { st_speech_stop(self.handle, session) }
    }
    fn preview(&self, request: PreviewRequest) {
        let v = voice(&request.voice);
        let text = c_string(&crate::code_blocks::mark_code_blocks(&request.text));
        // SAFETY: all pointers are valid NUL-terminated strings Swift copies before returning.
        unsafe {
            st_speech_preview(
                self.handle,
                request.id,
                text.as_ptr(),
                i32::from(request.prepare_as_reply),
                v.directory.as_ptr(),
                v.speaker,
                v.speed,
                v.digits,
                v.pronunciations.as_ptr(),
            );
        }
    }
    fn stop_preview(&self, id: u64) {
        // SAFETY: as above.
        unsafe { st_speech_stop_preview(self.handle, id) }
    }
    fn unload(&self) {
        // SAFETY: as above.
        unsafe { st_speech_unload(self.handle) }
    }
}

/// What would be spoken for `text`, one block per line. Loads no model and plays nothing.
pub fn prepared_text(
    text: &str,
    digit_by_digit: bool,
    pronunciations: &[smaller_talk_domain::Pronunciation],
) -> String {
    let pairs: Vec<[&str; 2]> = pronunciations
        .iter()
        .map(|p| [p.term.as_str(), p.speak_as.as_str()])
        .collect();
    let text = c_string(&crate::code_blocks::mark_code_blocks(text));
    let rules = c_string(&serde_json::to_string(&pairs).unwrap_or_else(|_| "[]".into()));
    // SAFETY: both strings are valid and NUL-terminated; the result is copied and released.
    unsafe {
        let raw = st_speech_prepare(text.as_ptr(), i32::from(digit_by_digit), rules.as_ptr());
        if raw.is_null() {
            return String::new();
        }
        let owned = CStr::from_ptr(raw).to_string_lossy().into_owned();
        st_speech_release(raw);
        owned
    }
}
