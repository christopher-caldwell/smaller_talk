//! Only start a child for a reading or preview. All process I/O runs off the UI thread.
use crate::{Command, pack::Helper};
use smaller_talk_application::{EngineEvent, PreviewRequest, ReadRequest, SpeechEngine};
use std::{
    io,
    process::Stdio,
    sync::{Arc, mpsc::SyncSender},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process,
    sync::mpsc,
};

type Sink = Box<dyn Fn(EngineEvent) + Send + Sync>;
enum Request {
    Send(Command),
    Unload(SyncSender<()>),
}
struct Client(mpsc::UnboundedSender<Request>);

pub fn start_engine(
    helper: Helper,
    runtime: &tokio::runtime::Handle,
    sink: Sink,
) -> Result<Arc<dyn SpeechEngine>, String> {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Err("Read aloud needs an Apple silicon Mac.".into());
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    runtime.spawn(async move {
        while let Some(request) = rx.recv().await {
            match request {
                Request::Unload(done) => {
                    let _ = done.send(());
                }
                Request::Send(first @ (Command::Read(_) | Command::Preview(_))) => {
                    let mut active = Active::default();
                    active.sent(&first);
                    if let Err(error) = run(&helper, first, &mut rx, &sink, &mut active).await {
                        let message = format!("Read Aloud stopped. {error}");
                        if let Some(session) = active.read {
                            sink(EngineEvent::Failed {
                                session,
                                message: message.clone(),
                            });
                        }
                        if let Some(id) = active.preview {
                            sink(EngineEvent::PreviewFailed { id, message });
                        }
                    }
                }
                _ => {}
            }
        }
    });
    Ok(Arc::new(Client(tx)))
}

// A preview can coexist with a paused reading. Late events must not end a newer session.
#[derive(Default)]
struct Active {
    read: Option<u64>,
    preview: Option<u64>,
}
impl Active {
    fn sent(&mut self, command: &Command) {
        match command {
            Command::Read(r) => self.read = Some(r.session),
            Command::Preview(p) => self.preview = Some(p.id),
            Command::Stop(id) if self.read == Some(*id) => self.read = None,
            Command::StopPreview(id) if self.preview == Some(*id) => self.preview = None,
            _ => {}
        }
    }
    fn received(&mut self, event: &EngineEvent) {
        match event {
            EngineEvent::Finished { session } | EngineEvent::Failed { session, .. }
                if self.read == Some(*session) =>
            {
                self.read = None
            }
            EngineEvent::PreviewFinished { id } | EngineEvent::PreviewFailed { id, .. }
                if self.preview == Some(*id) =>
            {
                self.preview = None
            }
            _ => {}
        }
    }
}

async fn run(
    helper: &Helper,
    first: Command,
    rx: &mut mpsc::UnboundedReceiver<Request>,
    sink: &Sink,
    active: &mut Active,
) -> io::Result<()> {
    let helper = helper.clone();
    let path = tokio::task::spawn_blocking(move || helper.verified_path()).await??;
    let mut child = process::Command::new(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = Some(first);
    let mut unloaded = None;
    while active.read.is_some() || active.preview.is_some() {
        if let Some(command) = next.take() {
            let mut line = serde_json::to_vec(&command)?;
            line.push(b'\n');
            input.write_all(&line).await?;
        }
        tokio::select! {
            request=rx.recv()=>match request{
                Some(Request::Send(command))=>{active.sent(&command); next=Some(command);}
                Some(Request::Unload(done))=>{unloaded=Some(done);break;}
                None=>break,
            },
            line=output.next_line()=>{
                let line=line?.ok_or_else(||io::Error::other("The speech helper exited unexpectedly."))?;
                let event=serde_json::from_str(&line)?;
                active.received(&event);
                sink(event);
            }
        }
    }
    // Killing a stopped session also interrupts any inference still running on its worker.
    let _ = child.kill().await;
    if let Some(done) = unloaded {
        let _ = done.send(());
    }
    Ok(())
}

impl Client {
    fn send(&self, command: Command) {
        let _ = self.0.send(Request::Send(command));
    }
}
impl SpeechEngine for Client {
    fn read(&self, r: ReadRequest) {
        self.send(Command::Read(r))
    }
    fn pause(&self, id: u64) {
        self.send(Command::Pause(id))
    }
    fn resume(&self, id: u64) {
        self.send(Command::Resume(id))
    }
    fn seek(&self, id: u64, seconds: f64) {
        self.send(Command::Seek(id, seconds))
    }
    fn stop(&self, id: u64) {
        self.send(Command::Stop(id))
    }
    fn preview(&self, r: PreviewRequest) {
        self.send(Command::Preview(r))
    }
    fn stop_preview(&self, id: u64) {
        self.send(Command::StopPreview(id))
    }
    fn unload(&self) {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        if self.0.send(Request::Unload(done)).is_ok() {
            let _ = wait.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_events_do_not_stop_a_new_reading_or_its_preview() {
        let mut active = Active {
            read: Some(2),
            preview: Some(3),
        };
        active.received(&EngineEvent::Finished { session: 1 });
        active.sent(&Command::StopPreview(1));
        assert_eq!(active.read, Some(2));
        assert_eq!(active.preview, Some(3));
        active.received(&EngineEvent::PreviewFinished { id: 3 });
        assert_eq!(active.preview, None);
        assert_eq!(active.read, Some(2));
        active.sent(&Command::Stop(2));
        assert_eq!(active.read, None);
    }
}
