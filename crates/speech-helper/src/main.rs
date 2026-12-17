//! Private child of Smaller Talk. Never log requests or pass chat text in process arguments.
use smaller_talk_speech::Command;
use std::io::{self, BufRead, Write};

fn main() -> io::Result<()> {
    let engine = smaller_talk_speech_helper::start_engine(Box::new(|event| {
        let mut out = io::stdout().lock();
        if serde_json::to_writer(&mut out, &event).is_err()
            || out.write_all(b"\n").and_then(|_| out.flush()).is_err()
        {
            std::process::exit(1);
        }
    }))
    .map_err(io::Error::other)?;
    for line in io::stdin().lock().lines() {
        match serde_json::from_str::<Command>(&line?)? {
            Command::Read(request) => engine.read(request),
            Command::Pause(id) => engine.pause(id),
            Command::Resume(id) => engine.resume(id),
            Command::Seek(id, seconds) => engine.seek(id, seconds),
            Command::Stop(id) => engine.stop(id),
            Command::Preview(request) => engine.preview(request),
            Command::StopPreview(id) => engine.stop_preview(id),
        }
    }
    Ok(())
}
