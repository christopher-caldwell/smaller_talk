//! Read aloud adapters: the in-process speech engine and the local model store.
mod models;
pub use models::{CurlFetcher, Fetcher, ModelSpec, ModelStore};

use smaller_talk_application::{EngineEvent, SpeechEngine};
use std::sync::Arc;

mod code_blocks;
#[cfg(speech_native)]
mod native;
#[cfg(speech_native)]
mod phonemes;
#[cfg(speech_native)]
pub use native::prepared_text;

/// Create the engine. It loads no model and opens no audio until a reading or preview starts.
/// `sink` receives every report, from a thread of the engine's own.
#[cfg(speech_native)]
pub fn start_engine(
    sink: Box<dyn Fn(EngineEvent) + Send + Sync>,
) -> Result<Arc<dyn SpeechEngine>, String> {
    Ok(native::NativeEngine::new(sink))
}

#[cfg(not(speech_native))]
pub fn start_engine(
    _sink: Box<dyn Fn(EngineEvent) + Send + Sync>,
) -> Result<Arc<dyn SpeechEngine>, String> {
    Err("Read aloud needs an Apple silicon Mac.".into())
}
