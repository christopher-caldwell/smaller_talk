//! Read aloud through the real view, with recording fakes for the engine and the model store.
//! Nothing here downloads a model or plays a sound.
use super::*;
use crate::shell::run_blocks::tests::{Harness, wait};
use gpui::TestAppContext;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Models {
    installed: Mutex<bool>,
    installs: AtomicUsize,
    removals: AtomicUsize,
    /// When set, `remove` waits for this to be released, then fails if `fail_remove` is set.
    hold_remove: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    fail_remove: std::sync::atomic::AtomicBool,
}
impl SpeechModelStore for Models {
    fn directory(&self, _: &str) -> Option<std::path::PathBuf> {
        (*self.installed.lock().unwrap()).then(|| "/fixture/model".into())
    }
    fn install(&self, _: &str, progress: &dyn Fn(u64, u64)) -> Result<(), ModelError> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        progress(5, 10);
        *self.installed.lock().unwrap() = true;
        Ok(())
    }
    fn remove(&self, _: &str) -> Result<(), ModelError> {
        self.removals.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = self.hold_remove.lock().unwrap().take() {
            let _ = gate.recv();
        }
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err(ModelError::Failed("Could not delete the model.".into()));
        }
        *self.installed.lock().unwrap() = false;
        Ok(())
    }
}

#[derive(Default)]
struct Engine {
    log: Mutex<Vec<String>>,
    reads: Mutex<Vec<ReadRequest>>,
}
impl SpeechEngine for Engine {
    fn read(&self, request: ReadRequest) {
        self.log
            .lock()
            .unwrap()
            .push(format!("read {}", request.session));
        self.reads.lock().unwrap().push(request);
    }
    fn pause(&self, s: u64) {
        self.log.lock().unwrap().push(format!("pause {s}"));
    }
    fn resume(&self, s: u64) {
        self.log.lock().unwrap().push(format!("resume {s}"));
    }
    fn seek(&self, s: u64, _: f64) {
        self.log.lock().unwrap().push(format!("seek {s}"));
    }
    fn stop(&self, s: u64) {
        self.log.lock().unwrap().push(format!("stop {s}"));
    }
    fn preview(&self, r: PreviewRequest) {
        self.log.lock().unwrap().push(format!("preview {}", r.text));
    }
    fn stop_preview(&self, _: u64) {}
    fn unload(&self) {
        self.log.lock().unwrap().push("unload".into());
    }
}

struct Rig {
    harness: Harness,
    models: Arc<Models>,
    engine: Arc<Engine>,
    sink: Arc<Mutex<Option<EngineSink>>>,
}

fn rig(installed: bool) -> Rig {
    let mut harness = Harness::new();
    let models = Arc::new(Models::default());
    *models.installed.lock().unwrap() = installed;
    let engine = Arc::new(Engine::default());
    let sink = Arc::new(Mutex::new(None));
    let (engine_for_view, sink_for_view) = (engine.clone(), sink.clone());
    harness.services.speech = SpeechServices {
        models: models.clone(),
        engine: Arc::new(move |s| {
            *sink_for_view.lock().unwrap() = Some(s);
            Ok(engine_for_view.clone())
        }),
    };
    Rig {
        harness,
        models,
        engine,
        sink,
    }
}

const REPLY: &str = "Done.\n\n```sh\necho secret\n```";

fn complete(view: &Entity<ChatsView>, chat: Uuid, message: Uuid, cx: &mut gpui::VisualTestContext) {
    view.update(cx, |v, cx| {
        v.apply_conversation(
            ConversationEvent::ReplyCompleted {
                completed_at_ms: 123,
                chat_id: chat,
                message_id: message,
            },
            cx,
        )
    });
}

#[gpui::test]
fn only_a_completed_displayed_reply_is_readable_and_nothing_starts_by_itself(
    cx: &mut TestAppContext,
) {
    let mut r = rig(true);
    let (view, cx) = r.harness.open(REPLY, cx);
    let chat = r.harness.chat;
    let message = view.read_with(cx, |v, _| v.states[&chat].messages.last().unwrap().id);
    // A persisted-looking assistant row with no completion record is not readable.
    assert!(!view.read_with(cx, |v, _| v.reply_readable(chat, message)));
    // Streaming text under a fresh id is not readable either.
    let streaming = Uuid::new_v4();
    view.update(cx, |v, cx| {
        v.apply_conversation(
            ConversationEvent::AssistantDelta {
                chat_id: chat,
                message_id: streaming,
                delta: "Partial".into(),
            },
            cx,
        )
    });
    assert!(!view.read_with(cx, |v, _| v.reply_readable(chat, streaming)));
    // An earlier completed reply stays readable while another streams.
    complete(&view, chat, message, cx);
    assert!(view.read_with(cx, |v, _| v.reply_readable(chat, message)));
    assert!(!view.read_with(cx, |v, _| v.reply_readable(chat, streaming)));
    // A stale click on the streaming row, or on an unknown row, does nothing.
    view.update_in(cx, |v, window, cx| {
        v.read_aloud(chat, streaming, window, cx);
        v.read_aloud(chat, Uuid::new_v4(), window, cx);
    });
    // None of this started a reading, a preview or a download.
    assert!(r.engine.log.lock().unwrap().is_empty());
    assert_eq!(r.models.installs.load(Ordering::SeqCst), 0);
}

#[gpui::test]
fn clicking_read_aloud_without_a_model_opens_settings_and_downloads_nothing(
    cx: &mut TestAppContext,
) {
    let mut r = rig(false);
    let (view, cx) = r.harness.open(REPLY, cx);
    let chat = r.harness.chat;
    let message = view.read_with(cx, |v, _| v.states[&chat].messages.last().unwrap().id);
    complete(&view, chat, message, cx);
    view.update_in(cx, |v, window, cx| v.read_aloud(chat, message, window, cx));
    assert!(view.read_with(cx, |v, _| {
        v.settings_open && v.settings_section == settings::SettingsSection::ReadAloud
    }));
    assert_eq!(r.models.installs.load(Ordering::SeqCst), 0);
    assert!(r.engine.log.lock().unwrap().is_empty());
    assert_eq!(
        view.read_with(cx, |v, _| v.read_aloud.player.as_ref().unwrap().state()),
        PlayerState::Idle
    );
}

#[gpui::test]
fn a_click_reads_a_snapshot_of_the_displayed_text_once_and_events_follow_the_session(
    cx: &mut TestAppContext,
) {
    let mut r = rig(true);
    let (view, cx) = r.harness.open(REPLY, cx);
    let chat = r.harness.chat;
    let message = view.read_with(cx, |v, _| v.states[&chat].messages.last().unwrap().id);
    complete(&view, chat, message, cx);
    // Choose the installed model; selecting it must not speak.
    view.update(cx, |v, cx| {
        let mut next = v.settings_for_edit();
        next.read_aloud.model = Some("kokoro-multi-lang-v1_0".into());
        v.save_global(next, cx);
    });
    wait(&view, cx, |v| v.app_settings.read_aloud.model.is_some());
    assert!(r.engine.log.lock().unwrap().is_empty());

    view.update_in(cx, |v, window, cx| v.read_aloud(chat, message, window, cx));
    {
        let reads = r.engine.reads.lock().unwrap();
        assert_eq!(reads.len(), 1);
        assert_eq!(
            reads[0].text, REPLY,
            "the displayed reply, fence included, is sent for preparation"
        );
        assert_eq!(reads[0].voice.speaker, 3);
        assert!(
            reads[0]
                .voice
                .pronunciations
                .iter()
                .any(|p| p.term == "API")
        );
    }
    let session = r.engine.reads.lock().unwrap()[0].session;
    // The engine reports on its own thread; the view applies it.
    let sink = r.sink.lock().unwrap().take().unwrap();
    sink(EngineEvent::Playing { session });
    sink(EngineEvent::Progress {
        session,
        position: 1.0,
        generated: 3.0,
        generation_done: false,
    });
    sink(EngineEvent::Playing {
        session: session + 40,
    });
    wait(&view, cx, |v| {
        v.read_aloud
            .player
            .as_ref()
            .unwrap()
            .reading()
            .is_some_and(|r| r.generated == 3.0)
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.read_aloud.player.as_ref().unwrap().state()),
        PlayerState::Playing
    );
    // A second click replaces the first reading; only the new session may report.
    view.update_in(cx, |v, window, cx| v.read_aloud(chat, message, window, cx));
    assert_eq!(r.engine.reads.lock().unwrap().len(), 2);
    assert!(
        r.engine
            .log
            .lock()
            .unwrap()
            .contains(&format!("stop {session}"))
    );
    sink(EngineEvent::Finished { session });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| v.read_aloud.player.as_ref().unwrap().state()),
        PlayerState::Preparing
    );
}

#[gpui::test]
fn download_is_one_deliberate_request_and_never_speaks(cx: &mut TestAppContext) {
    let mut r = rig(false);
    let (view, cx) = r.harness.open(REPLY, cx);
    assert_eq!(r.models.installs.load(Ordering::SeqCst), 0);
    view.update(cx, |v, cx| v.install_model("kokoro-multi-lang-v1_0", cx));
    // A second click while it runs does not start another.
    view.update(cx, |v, cx| v.install_model("kokoro-multi-lang-v1_0", cx));
    wait(&view, cx, |v| v.read_aloud.install == Install::Idle);
    assert_eq!(r.models.installs.load(Ordering::SeqCst), 1);
    wait(&view, cx, |v| {
        v.app_settings.read_aloud.model.as_deref() == Some("kokoro-multi-lang-v1_0")
    });
    assert!(r.engine.log.lock().unwrap().is_empty());
    assert_eq!(r.models.installs.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn removal_waits_while_the_model_is_in_use_then_clears_the_selection(cx: &mut TestAppContext) {
    let mut r = rig(true);
    let (view, cx) = r.harness.open(REPLY, cx);
    let chat = r.harness.chat;
    let message = view.read_with(cx, |v, _| v.states[&chat].messages.last().unwrap().id);
    complete(&view, chat, message, cx);
    view.update(cx, |v, cx| {
        let mut next = v.settings_for_edit();
        next.read_aloud.model = Some("kokoro-multi-lang-v1_0".into());
        v.save_global(next, cx);
    });
    wait(&view, cx, |v| v.app_settings.read_aloud.model.is_some());
    view.update_in(cx, |v, window, cx| v.read_aloud(chat, message, window, cx));
    view.update(cx, |v, cx| v.remove_model("kokoro-multi-lang-v1_0", cx));
    cx.run_until_parked();
    assert_eq!(r.models.removals.load(Ordering::SeqCst), 0, "in use");
    view.update(cx, |v, _| v.read_aloud.player.as_mut().unwrap().stop());
    view.update(cx, |v, cx| v.remove_model("kokoro-multi-lang-v1_0", cx));
    wait(&view, cx, |v| v.app_settings.read_aloud.model.is_none());
    assert_eq!(r.models.removals.load(Ordering::SeqCst), 1);
    assert_eq!(
        r.models.installs.load(Ordering::SeqCst),
        0,
        "removal never reinstalls"
    );
}

#[gpui::test]
fn the_shortened_and_original_readings_each_use_what_is_displayed(cx: &mut TestAppContext) {
    let mut r = rig(true);
    let (view, cx) = r.harness.open(REPLY, cx);
    let chat = r.harness.chat;
    let message = view.read_with(cx, |v, _| v.states[&chat].messages.last().unwrap().clone());
    complete(&view, chat, message.id, cx);
    view.update(cx, |v, cx| {
        let mut next = v.settings_for_edit();
        next.read_aloud.model = Some("kokoro-multi-lang-v1_0".into());
        v.save_global(next, cx);
    });
    wait(&view, cx, |v| v.app_settings.read_aloud.model.is_some());
    view.update_in(cx, |v, window, cx| {
        v.read_aloud(chat, message.id, window, cx)
    });
    view.update(cx, |v, _| {
        v.show_shortened_for_test(&message, "Short version.")
    });
    view.update_in(cx, |v, window, cx| {
        v.read_aloud(chat, message.id, window, cx)
    });
    let reads = r.engine.reads.lock().unwrap();
    assert_eq!(reads[0].text, REPLY);
    assert_eq!(reads[1].text, "Short version.");
}

fn select_model(view: &Entity<ChatsView>, cx: &mut gpui::VisualTestContext) {
    view.update(cx, |v, cx| {
        let mut next = v.settings_for_edit();
        next.read_aloud.model = Some("kokoro-multi-lang-v1_0".into());
        v.save_global(next, cx);
    });
    wait(view, cx, |v| v.app_settings.read_aloud.model.is_some());
}

#[gpui::test]
fn a_slow_removal_blocks_every_conflicting_action_and_a_failure_clears_it(cx: &mut TestAppContext) {
    let mut r = rig(true);
    let (view, cx) = r.harness.open(REPLY, cx);
    let chat = r.harness.chat;
    let message = view.read_with(cx, |v, _| v.states[&chat].messages.last().unwrap().id);
    complete(&view, chat, message, cx);
    select_model(&view, cx);
    let (release, gate) = std::sync::mpsc::channel();
    *r.models.hold_remove.lock().unwrap() = Some(gate);
    r.models.fail_remove.store(true, Ordering::SeqCst);

    view.update(cx, |v, cx| v.remove_model("kokoro-multi-lang-v1_0", cx));
    assert!(
        view.read_with(cx, |v, _| v.read_aloud.removing),
        "marked at once"
    );
    // While the removal waits, nothing else may start or load the model.
    view.update_in(cx, |v, window, cx| v.read_aloud(chat, message, window, cx));
    view.update(cx, |v, cx| {
        v.preview("Hello".into(), false, cx);
        v.install_model("kokoro-multi-lang-v1_0", cx);
        v.remove_model("kokoro-multi-lang-v1_0", cx);
    });
    assert!(r.engine.reads.lock().unwrap().is_empty(), "no reading");
    assert!(
        !r.engine
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("preview")),
        "no preview"
    );
    assert_eq!(r.models.installs.load(Ordering::SeqCst), 0, "no install");
    release.send(()).unwrap();
    wait(&view, cx, |v| !v.read_aloud.removing);
    assert_eq!(
        r.models.removals.load(Ordering::SeqCst),
        1,
        "one removal only"
    );
    assert!(
        view.read_with(cx, |v, _| v.read_aloud.feedback.is_some()),
        "error shown"
    );
    assert!(
        view.read_with(cx, |v, _| v.app_settings.read_aloud.model.is_some()),
        "kept"
    );
    // A failed removal leaves everything usable again.
    view.update_in(cx, |v, window, cx| v.read_aloud(chat, message, window, cx));
    assert_eq!(r.engine.reads.lock().unwrap().len(), 1);
}
