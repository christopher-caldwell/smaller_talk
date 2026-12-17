//! The desktop side of Read Aloud. Only the helper links the native speech engine.
mod models;
pub use models::{CurlFetcher, Fetcher, ModelSpec, ModelStore};

use serde::{Deserialize, Serialize};
use smaller_talk_application::{PreviewRequest, ReadRequest};

/// One JSON line per command on the helper's private stdin. Stdout carries EngineEvent lines.
#[derive(Serialize, Deserialize)]
pub enum Command {
    Read(ReadRequest),
    Pause(u64),
    Resume(u64),
    Seek(u64, f64),
    Stop(u64),
    Preview(PreviewRequest),
    StopPreview(u64),
}

mod client;
mod pack;
pub use client::start_engine;
pub use pack::{Helper, RELEASE_KEY, SpeechPack};
