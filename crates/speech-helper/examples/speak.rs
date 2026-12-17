//! Developer check, never run by tests: install a model from an archive already on disk (its
//! pinned checksum is still verified), then speak a synthetic sample through the real engine.
//!
//!   cargo run -p smaller-talk-speech-helper --example speak -- DATA_DIR ARCHIVE.tar.bz2 [say|digits|install]
use smaller_talk_application::{EngineEvent, ReadAloudPlayer, SpeechModelStore, Voice};
use smaller_talk_domain::{ReadAloudSettings, SPEECH_MODELS};
use smaller_talk_speech::{Fetcher, ModelSpec, ModelStore};
use smaller_talk_speech_helper::start_engine;
use std::{path::Path, sync::mpsc, time::Duration};
use uuid::Uuid;

struct LocalFile(std::path::PathBuf);
impl Fetcher for LocalFile {
    fn fetch(&self, _: &str, destination: &Path, progress: &dyn Fn(u64)) -> Result<(), String> {
        std::fs::copy(&self.0, destination).map_err(|e| e.to_string())?;
        progress(1);
        Ok(())
    }
}

const SAMPLE: &str = "# Check\n\nThe API returned 4096 items in 2.5 seconds. See [the guide](https://example.com/x) first.\n\n```\nsecretword\n```\n\n| Name | Count |\n| --- | --- |\n| alpha | 12 |\n";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (data, archive) = (Path::new(&args[1]), Path::new(&args[2]));
    let mode = args.get(3).map_or("say", String::as_str);
    let model = &SPEECH_MODELS[0];
    let spec = ModelSpec {
        id: model.id.into(),
        url: model.url.into(),
        sha256: model.sha256.into(),
        size_bytes: model.size_bytes,
    };
    let store = ModelStore::with_fetcher(data, vec![spec], Box::new(LocalFile(archive.into())));
    if store.directory(model.id).is_none() {
        store.install(model.id, &|_, _| {}).expect("install");
        println!("installed {}", model.id);
    }
    if mode == "install" {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let engine = start_engine(Box::new(move |event| {
        let _ = tx.send(event);
    }))
    .expect("engine");
    let mut player = ReadAloudPlayer::new(engine);
    let settings = ReadAloudSettings {
        digit_by_digit: mode == "digits",
        ..Default::default()
    };
    let voice = Voice {
        model_dir: store.directory(model.id).unwrap(),
        speaker: settings.speaker,
        speed_percent: settings.speed_percent,
        digit_by_digit: settings.digit_by_digit,
        pronunciations: settings.effective_pronunciations(),
    };
    let started = std::time::Instant::now();
    player.start(Uuid::new_v4(), Uuid::new_v4(), SAMPLE.into(), voice);
    let mut first = None;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(120)) {
        if matches!(event, EngineEvent::Playing { .. }) && first.is_none() {
            first = Some(started.elapsed());
            println!("first audio after {:?}", first.unwrap());
        }
        let done = matches!(
            event,
            EngineEvent::Finished { .. } | EngineEvent::Failed { .. }
        );
        if let EngineEvent::Progress {
            position,
            generated,
            generation_done,
            ..
        } = &event
        {
            println!("progress {position:.1}s of {generated:.1}s done={generation_done}");
        } else {
            println!("{event:?}");
        }
        player.handle(event);
        if done {
            break;
        }
    }
    println!("state {:?}", player.state());
}
