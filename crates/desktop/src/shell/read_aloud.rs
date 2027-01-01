//! Read aloud in the shell: the Read aloud button on a completed reply, the single shared
//! player above the focused composer, and the Settings → Read Aloud page.
//!
//! Nothing here speaks or downloads except in answer to a click on Read aloud, Preview or
//! Download. Replies are read from a snapshot taken at the click.
use super::settings::{caption, separator, setting_row, surface, toggle_row};
use super::*;
use std::{cell::Cell, rc::Rc};

pub type EngineSink = Box<dyn Fn(EngineEvent) + Send + Sync>;

/// Creates the engine, given where to send its reports.
pub type EngineFactory =
    Arc<dyn Fn(EngineSink) -> Result<Arc<dyn SpeechEngine>, String> + Send + Sync>;

/// The speech capabilities, composed at startup.
#[derive(Clone)]
pub struct SpeechServices {
    pub models: Arc<dyn SpeechModelStore>,
    /// Creates the engine, given where to send its reports. It loads nothing until used.
    pub engine: EngineFactory,
}

impl SpeechServices {
    /// No model and no engine, for views that never speak.
    #[cfg(test)]
    pub fn unavailable() -> Self {
        struct NoModels;
        impl SpeechModelStore for NoModels {
            fn directory(&self, _: &str) -> Option<std::path::PathBuf> {
                None
            }
            fn install(&self, _: &str, _: &dyn Fn(u64, u64)) -> Result<(), ModelError> {
                Err(ModelError::Failed("unavailable".into()))
            }
            fn remove(&self, _: &str) -> Result<(), ModelError> {
                Ok(())
            }
        }
        Self {
            models: Arc::new(NoModels),
            engine: Arc::new(|_| Err("Read aloud is unavailable here.".into())),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Install {
    Idle,
    Running { id: String, done: u64, total: u64 },
    Failed { id: String, message: String },
}

pub(super) struct ReadAloudUi {
    pub player: Option<ReadAloudPlayer>,
    engine: Option<Arc<dyn SpeechEngine>>,
    pub unavailable: Option<String>,
    pub install: Install,
    /// A model removal is under way; reading, previewing, installing and removing wait for it.
    pub removing: bool,
    pub term: Entity<Composer>,
    pub speak_as: Entity<Composer>,
    /// The term being edited; None while adding a new one.
    pub editing: Option<String>,
    pub feedback: Option<String>,
    track: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
}

impl ReadAloudUi {
    pub(super) fn new(
        services: &SpeechServices,
        sender: mpsc::UnboundedSender<UiEvent>,
        cx: &mut Context<ChatsView>,
    ) -> Self {
        let created = (services.engine)(Box::new(move |event| {
            let _ = sender.send(UiEvent::Speech(event));
        }));
        let (engine, unavailable) = match created {
            Ok(engine) => (Some(engine), None),
            Err(reason) => (None, Some(reason)),
        };
        let term = cx.new(Composer::new_single_line);
        let speak_as = cx.new(Composer::new_single_line);
        term.update(cx, |e, _| {
            e.set_font_size(13.);
            e.set_placeholder("Term, such as Kubernetes")
        });
        speak_as.update(cx, |e, _| {
            e.set_font_size(13.);
            e.set_placeholder("How it should sound")
        });
        Self {
            player: engine.clone().map(ReadAloudPlayer::new),
            engine,
            unavailable,
            install: Install::Idle,
            removing: false,
            term,
            speak_as,
            editing: None,
            feedback: None,
            track: Rc::new(Cell::new(None)),
        }
    }

    /// Silence and release everything. Called as the window closes.
    pub(super) fn shutdown(&mut self) {
        if let Some(player) = &mut self.player {
            player.stop();
        }
    }
}

#[cfg(test)]
mod tests;

const SAMPLE: &str = "Request 4096 returned in 2.5 seconds through the API.";

fn clock(seconds: f64) -> String {
    let whole = seconds.max(0.0) as u64;
    format!("{}:{:02}", whole / 60, whole % 60)
}

fn speed_label(percent: u32) -> &'static str {
    match percent {
        80 => "0.8×",
        100 => "1×",
        115 => "1.15×",
        130 => "1.3×",
        _ => "1.5×",
    }
}

fn mebibytes(bytes: u64) -> String {
    format!("{} MiB", bytes.div_ceil(1024 * 1024))
}

impl ChatsView {
    /// The one rule for whether a reply may be read: an assistant message that ended a
    /// successful turn, with something to say in the form it is displayed.
    pub(super) fn reply_readable(&self, chat: Uuid, message: Uuid) -> bool {
        let Some(found) = self
            .states
            .get(&chat)
            .and_then(|s| s.messages.iter().find(|m| m.id == message))
        else {
            return false;
        };
        found.role == MessageRole::Assistant
            && self.rewriting.completed.contains_key(&message)
            && !self.displayed_response(found).0.trim().is_empty()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn read_aloud_enabled(&self) -> bool {
        !self.read_aloud.removing
            && self
                .read_voice(&self.settings_for_edit().read_aloud)
                .is_some()
    }

    /// Everything needed to speak, or None until a model is chosen and installed.
    fn read_voice(&self, settings: &ReadAloudSettings) -> Option<Voice> {
        let model = settings.model.as_deref()?;
        Some(Voice {
            model_dir: self.services.speech.models.directory(model)?,
            speaker: settings.speaker,
            speed_percent: settings.speed_percent,
            digit_by_digit: settings.digit_by_digit,
            pronunciations: settings.effective_pronunciations(),
        })
    }

    /// The only way a reading starts: a click on Read aloud for one completed reply.
    pub(super) fn read_aloud(
        &mut self,
        chat: Uuid,
        message_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The row may have changed since it was drawn; check again, by identity.
        if self.read_aloud.removing || !self.reply_readable(chat, message_id) {
            return;
        }
        let Some(message) = self
            .states
            .get(&chat)
            .and_then(|s| s.messages.iter().find(|m| m.id == message_id))
            .cloned()
        else {
            return;
        };
        if self.read_aloud.player.is_none() {
            self.banner = self.read_aloud.unavailable.clone();
            cx.notify();
            return;
        }
        let settings = self.settings_for_edit().read_aloud;
        let Some(voice) = self.read_voice(&settings) else {
            // No usable model: point to Settings. Nothing is downloaded or left waiting.
            self.read_aloud.feedback = Some(
                "Enable Read Aloud or select an installed voice model, then try again.".into(),
            );
            self.open_settings(window, cx);
            self.select_settings_section(settings::SettingsSection::ReadAloud);
            return;
        };
        let shown = self.displayed_response(&message).0;
        let text = smaller_talk_application::readable_artifacts(&shown).into_owned();
        if let Some(player) = &mut self.read_aloud.player {
            player.start(chat, message_id, text, voice);
        }
        cx.notify();
    }

    pub(crate) fn render_read_aloud_button(
        &self,
        chat: Uuid,
        message_id: Uuid,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        self.reply_readable(chat, message_id).then(|| {
            button(element_id("read-aloud", message_id), "")
                .aria_label("Read aloud")
                .w(px(28.))
                .h(px(28.))
                .px_0()
                .py_0()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .tooltip(hint("Read aloud"))
                .child(icon("speaker").text_color(rgb(MUTED)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.read_aloud(chat, message_id, window, cx)
                }))
        })
    }

    pub(super) fn speech_event(&mut self, event: EngineEvent, cx: &mut Context<Self>) {
        if let Some(player) = &mut self.read_aloud.player {
            player.handle(event);
            cx.notify();
        }
    }

    // MARK: The shared player

    pub(super) fn render_read_player(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let player = self.read_aloud.player.as_ref()?;
        let reading = player.reading()?;
        let state = player.state();
        let source = self
            .chats
            .iter()
            .find(|c| c.id == reading.chat_id)
            .map_or_else(|| "a chat".to_owned(), |c| self.display_title(c));
        let status = match state {
            PlayerState::Preparing => "Preparing speech…".to_owned(),
            PlayerState::Error => reading
                .error
                .clone()
                .unwrap_or_else(|| "Reading failed.".into()),
            _ => {
                let generated = if reading.generation_done {
                    format!("{} total", clock(reading.generated))
                } else {
                    format!("{} generated so far", clock(reading.generated))
                };
                let waiting = if reading.buffering && state == PlayerState::Playing {
                    " · waiting for more audio"
                } else {
                    ""
                };
                let verb = if state == PlayerState::Finished {
                    "Finished"
                } else {
                    ""
                };
                format!(
                    "{verb}{}{} / {generated}{waiting}",
                    if verb.is_empty() { "" } else { " · " },
                    clock(reading.position)
                )
            }
        };
        let seekable = matches!(state, PlayerState::Playing | PlayerState::Paused);
        let track_width = (reading.generated * 4.0).clamp(40.0, 240.0) as f32;
        let fraction = if reading.generated > 0.0 {
            (reading.position / reading.generated).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let bounds = self.read_aloud.track.clone();
        let click_bounds = self.read_aloud.track.clone();
        let scrubber = div()
            .id("read-aloud-scrubber")
            .w(px(track_width))
            .h(px(20.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .relative()
            .when(seekable, |s| s.cursor_pointer())
            .tooltip(hint("Move within the audio generated so far"))
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgb(PANEL_HOVER))
                    .child(
                        div()
                            .w(px(track_width * fraction))
                            .h_full()
                            .rounded_full()
                            .bg(rgb(ACCENT)),
                    ),
            )
            .child(
                gpui::canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    let Some(b) = click_bounds.get() else { return };
                    let generated = this
                        .read_aloud
                        .player
                        .as_ref()
                        .and_then(|p| p.reading())
                        .map_or(0.0, |r| r.generated);
                    let width = f64::from(f32::from(b.size.width));
                    if width > 0.0 {
                        let at = f64::from(f32::from(event.position.x - b.origin.x)) / width;
                        if let Some(player) = &mut this.read_aloud.player {
                            player.seek(at.clamp(0.0, 1.0) * generated);
                        }
                    }
                    cx.notify();
                }),
            );
        let skip = |id: &'static str, label: &'static str, delta: f64, cx: &mut Context<Self>| {
            compact_button(id, label)
                .tooltip(hint(if delta < 0.0 {
                    "Back 10 seconds"
                } else {
                    "Forward 10 seconds"
                }))
                .when(!seekable, |b| b.opacity(0.4))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(player) = &mut this.read_aloud.player
                        && let Some(at) = player.reading().map(|r| r.position + delta)
                    {
                        player.seek(at);
                    }
                    cx.notify();
                }))
        };
        let active = matches!(state, PlayerState::Preparing | PlayerState::Playing);
        Some(
            div()
                .id("read-aloud-player")
                .w_full()
                .max_w(px(800.))
                .rounded_lg()
                .bg(rgb(PANEL))
                .px_3()
                .py_2()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(TEXT))
                                .truncate()
                                .child(format!("Reading from {source}")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(if state == PlayerState::Error {
                                    DANGER
                                } else {
                                    MUTED
                                }))
                                .child(status),
                        ),
                )
                .when(
                    state != PlayerState::Error && state != PlayerState::Finished,
                    |p| {
                        p.child(
                            compact_button(
                                "read-aloud-pause",
                                if active { "Pause" } else { "Resume" },
                            )
                            .tooltip(hint(if active {
                                "Pause reading"
                            } else {
                                "Resume reading"
                            }))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(player) = &mut this.read_aloud.player {
                                        if matches!(player.state(), PlayerState::Paused) {
                                            player.resume();
                                        } else {
                                            player.pause();
                                        }
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(skip("read-aloud-back", "−10s", -10.0, cx))
                        .child(scrubber)
                        .child(skip(
                            "read-aloud-forward",
                            "+10s",
                            10.0,
                            cx,
                        ))
                    },
                )
                .child(
                    compact_button(
                        "read-aloud-stop",
                        if matches!(state, PlayerState::Error | PlayerState::Finished) {
                            "Close"
                        } else {
                            "Stop"
                        },
                    )
                    .tooltip(hint("Stop reading"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(player) = &mut this.read_aloud.player {
                            player.stop();
                        }
                        cx.notify();
                    })),
                ),
        )
    }

    // MARK: Models

    pub(super) fn install_model(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.read_aloud.removing || matches!(self.read_aloud.install, Install::Running { .. }) {
            return;
        }
        let Some(model) = speech_model(id) else {
            return;
        };
        self.read_aloud.install = Install::Running {
            id: id.into(),
            done: 0,
            total: model.size_bytes,
        };
        let models = self.services.speech.models.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn_blocking(move || {
            let progress = sender.clone();
            let result = models
                .install(id, &|done, total| {
                    let _ = progress.send(UiEvent::ModelProgress(done, total));
                })
                .map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::ModelInstalled(id.into(), result));
        });
        cx.notify();
    }

    pub(super) fn model_installed(
        &mut self,
        id: String,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                self.read_aloud.install = Install::Idle;
                // Installing makes it available. It never speaks, and never starts a reading.
                let mut next = self.settings_for_edit();
                if next.read_aloud.model.is_none() {
                    next.read_aloud.model = Some(id);
                    self.save_global(next, cx);
                }
            }
            Err(message) => self.read_aloud.install = Install::Failed { id, message },
        }
        cx.notify();
    }

    pub(super) fn remove_model(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.model_in_use() {
            return;
        }
        if let Some(player) = &mut self.read_aloud.player {
            player.stop();
        }
        self.read_aloud.removing = true;
        let models = self.services.speech.models.clone();
        let engine = self.read_aloud.engine.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn_blocking(move || {
            if let Some(engine) = engine {
                engine.unload();
            }
            let result = models.remove(id).map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::ModelRemoved(id.into(), result));
        });
        cx.notify();
    }

    pub(super) fn model_removed(
        &mut self,
        id: String,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        self.read_aloud.removing = false;
        match result {
            Ok(()) => {
                self.read_aloud.install = Install::Idle;
                let mut next = self.settings_for_edit();
                if next.read_aloud.model.as_deref() == Some(id.as_str()) {
                    next.read_aloud.model = None;
                    self.save_global(next, cx);
                }
                self.read_aloud.feedback = None;
            }
            Err(message) => self.read_aloud.feedback = Some(message),
        }
        cx.notify();
    }

    fn model_in_use(&self) -> bool {
        self.read_aloud
            .player
            .as_ref()
            .is_some_and(|p| p.is_using_model())
            || self.read_aloud.removing
            || matches!(self.read_aloud.install, Install::Running { .. })
    }

    // MARK: Previews and pronunciations

    fn preview(&mut self, text: String, prepare_as_reply: bool, cx: &mut Context<Self>) {
        if self.read_aloud.removing {
            return;
        }
        let settings = self.settings_for_edit().read_aloud;
        let Some(voice) = self.read_voice(&settings) else {
            self.read_aloud.feedback = Some("Install and choose a model to preview.".into());
            cx.notify();
            return;
        };
        let Some(player) = &mut self.read_aloud.player else {
            return;
        };
        self.read_aloud.feedback = match player.preview(text, prepare_as_reply, voice) {
            Ok(()) => None,
            Err(PreviewRefused::PauseFirst) => Some("Pause the reading before previewing.".into()),
        };
        cx.notify();
    }

    fn preview_draft_pronunciation(&mut self, cx: &mut Context<Self>) {
        let spoken = self
            .read_aloud
            .speak_as
            .read(cx)
            .content()
            .trim()
            .to_owned();
        if spoken.is_empty() || spoken.chars().count() > MAX_SPOKEN_CHARS {
            self.read_aloud.feedback = Some(PronunciationError::EmptySpeakAs.to_string());
            cx.notify();
            return;
        }
        self.preview(spoken, false, cx);
    }

    fn edit_pronunciation(
        &mut self,
        term: &str,
        spoken: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.read_aloud.editing = Some(term.to_owned());
        self.read_aloud
            .term
            .update(cx, |e, cx| e.set_content(term.to_owned(), window, cx));
        self.read_aloud
            .speak_as
            .update(cx, |e, cx| e.set_content(spoken.to_owned(), window, cx));
        self.read_aloud.feedback = None;
        cx.notify();
    }

    fn save_pronunciation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let term = self.read_aloud.term.read(cx).content();
        let spoken = self.read_aloud.speak_as.read(cx).content();
        let current = self.settings_for_edit();
        let replace = self.read_aloud.editing.as_deref() == Some(term.trim());
        match current
            .read_aloud
            .with_pronunciation(&term, &spoken, replace)
        {
            Ok(read_aloud) => {
                let mut next = current;
                next.read_aloud = read_aloud;
                self.save_global(next, cx);
                self.clear_pronunciation_form(window, cx);
            }
            Err(error) => self.read_aloud.feedback = Some(error.to_string()),
        }
        cx.notify();
    }

    fn clear_pronunciation_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read_aloud.editing = None;
        self.read_aloud.feedback = None;
        self.read_aloud
            .term
            .update(cx, |e, cx| e.set_content(String::new(), window, cx));
        self.read_aloud
            .speak_as
            .update(cx, |e, cx| e.set_content(String::new(), window, cx));
    }

    // MARK: Settings page

    pub(super) fn render_read_aloud_page(
        &self,
        settings: &AppSettings,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let read = &settings.read_aloud;
        let busy =
            self.read_aloud.removing || matches!(self.read_aloud.install, Install::Running { .. });
        let in_use = self.model_in_use();
        let mut models = surface().child(
            setting_row()
                .child(div().flex_1().text_size(px(13.)).child("No model"))
                .child(self.choice_button(
                    "read-model-none",
                    read.model.is_none(),
                    "None",
                    cx,
                    |this, cx| {
                        let mut next = this.settings_for_edit();
                        next.read_aloud.model = None;
                        this.save_global(next, cx);
                    },
                )),
        );
        for model in &SPEECH_MODELS {
            let installed = self.services.speech.models.directory(model.id).is_some();
            let id = model.id;
            let partial = !installed && self.services.speech.models.has_files(id);
            let state = match &self.read_aloud.install {
                Install::Running {
                    id: running,
                    done,
                    total,
                } if running == id => {
                    if *total == 0 {
                        format!("Downloading speech engine… {}", mebibytes(*done))
                    } else {
                        format!(
                            "Downloading model… {} of {}",
                            mebibytes(*done),
                            mebibytes(*total)
                        )
                    }
                }
                Install::Failed {
                    id: failed,
                    message,
                } if failed == id => {
                    format!("Download failed: {message}")
                }
                _ if installed => "Installed".to_owned(),
                _ if partial => "Setup incomplete · Resume to reuse existing files".to_owned(),
                _ => "Not installed".to_owned(),
            };
            let mut actions = row().flex_shrink_0();
            if installed {
                actions = actions.child(self.choice_button(
                    element_id("read-model-use", id),
                    read.model.as_deref() == Some(id),
                    if read.model.as_deref() == Some(id) {
                        "Selected"
                    } else {
                        "Use"
                    },
                    cx,
                    move |this, cx| {
                        let mut next = this.settings_for_edit();
                        next.read_aloud.model = Some(id.into());
                        this.save_global(next, cx);
                    },
                ));
            }
            if installed || partial {
                actions = actions.child(
                    compact_button(element_id("read-model-remove", id), "Remove Read Aloud")
                        .when(in_use, |b| b.opacity(0.4))
                        .tooltip(hint(if in_use {
                            "Stop reading and previews before removing the model"
                        } else {
                            "Delete the downloaded engine and model from this Mac"
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_model(id, cx))),
                );
            }
            if !installed {
                actions = actions.child(
                    compact_button(
                        element_id("read-model-download", id),
                        if matches!(self.read_aloud.install, Install::Failed { .. }) {
                            "Retry download"
                        } else if partial {
                            "Resume setup"
                        } else {
                            "Enable Read Aloud"
                        },
                    )
                    .when(busy, |b| b.opacity(0.4))
                    .on_click(cx.listener(move |this, _, _, cx| this.install_model(id, cx))),
                );
            }
            models = models.child(separator()).child(
                setting_row()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_size(px(13.)).child(model.name))
                            .child(caption(state)),
                    )
                    .child(actions),
            );
        }
        let selected = read.model.as_deref().and_then(speech_model);
        let mut voices = row().flex_wrap();
        for (speaker, name) in selected.map_or(&[][..], |m| m.speakers) {
            let speaker = *speaker;
            voices = voices.child(self.choice_button(
                element_id("read-speaker", speaker),
                read.speaker == speaker,
                *name,
                cx,
                move |this, cx| {
                    let mut next = this.settings_for_edit();
                    next.read_aloud.speaker = speaker;
                    this.save_global(next, cx);
                },
            ));
        }
        let mut speeds = row().flex_wrap();
        for speed in SPEEDS {
            speeds = speeds.child(self.choice_button(
                element_id("read-speed", speed),
                read.speed_percent == speed,
                speed_label(speed),
                cx,
                move |this, cx| {
                    let mut next = this.settings_for_edit();
                    next.read_aloud.speed_percent = speed;
                    this.save_global(next, cx);
                },
            ));
        }
        let voice = surface()
            .child(
                setting_row()
                    .flex_wrap()
                    .child(div().flex_1().text_size(px(13.)).child("Speaker"))
                    .child(if selected.is_some() {
                        voices
                    } else {
                        row().child(caption("Choose a model first"))
                    }),
            )
            .child(separator())
            .child(
                setting_row()
                    .flex_wrap()
                    .child(div().flex_1().text_size(px(13.)).child("Speed"))
                    .child(speeds),
            )
            .child(separator())
            .child(toggle_row(
                "read-digits",
                "Read numbers digit by digit",
                "Off reads 4096 as a number; on reads each digit.",
                Some(read.digit_by_digit),
                cx,
                |this, _, cx| {
                    let mut next = this.settings_for_edit();
                    next.read_aloud.digit_by_digit = !next.read_aloud.digit_by_digit;
                    this.save_global(next, cx);
                },
            ))
            .child(separator())
            .child(
                setting_row()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .child("Hear the current voice, speed and numbers"),
                    )
                    .child(
                        compact_button("read-preview-voice", "Preview voice").on_click(
                            cx.listener(|this, _, _, cx| this.preview(SAMPLE.into(), true, cx)),
                        ),
                    ),
            );
        let mut terms = surface();
        for (index, item) in read.effective_pronunciations().into_iter().enumerate() {
            let built_in = BUILT_IN_PRONUNCIATIONS.iter().any(|(t, _)| *t == item.term);
            let overridden = read.pronunciations.iter().any(|p| p.term == item.term);
            let (term, spoken) = (item.term.clone(), item.speak_as.clone());
            let (edit_term, edit_spoken, remove_term, preview_spoken) =
                (term.clone(), spoken.clone(), term.clone(), spoken.clone());
            if index > 0 {
                terms = terms.child(separator());
            }
            terms = terms.child(
                setting_row()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.)).child(term))
                            .child(caption(format!(
                                "{spoken}{}",
                                if built_in && !overridden {
                                    " · built in"
                                } else {
                                    ""
                                }
                            ))),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .child(
                                compact_button(element_id("read-term-preview", index), "Preview")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.preview(preview_spoken.clone(), false, cx)
                                    })),
                            )
                            .child(
                                compact_button(element_id("read-term-edit", index), "Edit")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_pronunciation(
                                            &edit_term,
                                            &edit_spoken,
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                            .when(overridden, |r| {
                                r.child(
                                    compact_button(
                                        element_id("read-term-remove", index),
                                        if built_in { "Restore" } else { "Remove" },
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let mut next = this.settings_for_edit();
                                            next.read_aloud =
                                                next.read_aloud.without_pronunciation(&remove_term);
                                            this.save_global(next, cx);
                                        },
                                    )),
                                )
                            }),
                    ),
            );
        }
        let form =
            surface()
                .child(
                    setting_row()
                        .child(div().w(px(80.)).text_size(px(13.)).child("Term"))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(self.read_aloud.term.clone()),
                        ),
                )
                .child(
                    setting_row()
                        .child(div().w(px(80.)).text_size(px(13.)).child("Speak as"))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(self.read_aloud.speak_as.clone()),
                        ),
                )
                .child(
                    setting_row()
                        .child(
                            compact_button("read-term-draft-preview", "Preview")
                                .tooltip(hint("Hear the draft without saving it"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.preview_draft_pronunciation(cx)
                                })),
                        )
                        .child(
                            compact_button(
                                "read-term-save",
                                if self.read_aloud.editing.is_some() {
                                    "Save change"
                                } else {
                                    "Add"
                                },
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.save_pronunciation(window, cx),
                            )),
                        )
                        .when(self.read_aloud.editing.is_some(), |r| {
                            r.child(compact_button("read-term-cancel", "Cancel").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.clear_pronunciation_form(window, cx);
                                    cx.notify();
                                }),
                            ))
                        }),
                );
        let size = SPEECH_MODELS[0].size_bytes;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(self.read_aloud.unavailable.clone(), |d, reason| d.child(caption(reason)))
            .child(models)
            .child(caption(format!(
                "Enabling Read Aloud downloads the signed speech engine (about 18 MiB) and Kokoro voices ({}) from GitHub. Existing voices are reused. Playback runs offline on this Mac only when you ask.",
                mebibytes(size)
            )))
            .child(voice)
            .child(div().text_size(px(13.)).child("Pronunciations"))
            .child(terms)
            .child(form)
            .when_some(self.read_aloud.feedback.clone(), |d, text| {
                d.child(div().text_size(px(12.)).text_color(rgb(DANGER)).child(text))
            })
            .when_some(
                self.read_aloud.player.as_ref().and_then(|p| p.preview_error().map(str::to_owned)),
                |d, text| d.child(div().text_size(px(12.)).text_color(rgb(DANGER)).child(text)),
            )
            .child(caption("Terms are matched exactly as typed. Saved changes apply to the next reading; a preview never changes a paused reading."))
    }

    fn choice_button(
        &self,
        id: impl Into<gpui::ElementId>,
        selected: bool,
        label: impl Into<String>,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        compact_button(id, label)
            .when(selected, |b| b.bg(rgb(PANEL_HOVER)).text_color(rgb(ACCENT)))
            .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
    }
}
