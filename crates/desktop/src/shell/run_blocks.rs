//! Commands run from a reply: their state, the button, the output panel under the block,
//! and the result sent back to the agent.

use super::*;
use crate::{
    markdown::{MarkdownBlock, parse_markdown},
    run::*,
};
use gpui::{Animation, AnimationExt, AnyElement, Pixels};
use std::time::Instant;

#[cfg(test)]
pub(super) mod tests;

/// Output lines shown while a command runs, and after it until "Show more".
const SHOWN_LINES: usize = 15;
const FONT_SIZE: f32 = 12.;
const LINE_HEIGHT: f32 = 18.;

#[derive(Debug, PartialEq)]
pub(crate) enum Delivery {
    Unsent,
    Sending,
    Sent,
    Failed(String),
}

pub(crate) struct Finished {
    pub status: RunStatus,
    pub duration: Duration,
    /// Dropped once the result has been queued.
    pub text: String,
}

pub(crate) struct CommandRun {
    /// Tells this run's events from those of an earlier run of the same block.
    pub id: u64,
    pub command: String,
    pub folder: PathBuf,
    handle: Option<RunHandle>,
    /// Typed answers to a prompt.
    pub input: Entity<Composer>,
    started: Instant,
    pub finished: Option<Finished>,
    stopping: bool,
    pub tail: String,
    pub total_lines: usize,
    pub line_mode: bool,
    /// The widest line seen, and whether newer text still has to be measured.
    width: Pixels,
    unmeasured: bool,
    pub expanded: bool,
    pub delivery: Delivery,
    scroll: ScrollHandle,
}

impl CommandRun {
    pub fn running(&self) -> bool {
        self.finished.is_none()
    }

    /// The output lines the panel shows.
    pub fn shown(&self) -> &str {
        if self.expanded {
            return &self.tail;
        }
        match self.tail.rmatch_indices('\n').nth(SHOWN_LINES - 1) {
            Some((at, _)) => &self.tail[at + 1..],
            None => &self.tail,
        }
    }

    fn shown_lines(&self) -> usize {
        if self.tail.is_empty() {
            0
        } else {
            self.shown().split('\n').count()
        }
    }

    /// Whether there is a finished result the user may still send.
    fn sendable(&self) -> bool {
        self.finished
            .as_ref()
            .is_some_and(|f| !matches!(f.status, RunStatus::Failed(_)))
            && matches!(self.delivery, Delivery::Unsent | Delivery::Failed(_))
    }

    /// Everything that decides the panel's height.
    fn shape(&self) -> (usize, bool, bool, bool, bool) {
        (
            self.shown_lines(),
            self.running(),
            // The arrow keys can wrap the row below the output.
            self.line_mode,
            self.sendable(),
            matches!(self.delivery, Delivery::Failed(_)),
        )
    }

    fn status_text(&self) -> String {
        let mut text = match &self.finished {
            None if self.stopping => "Stopping…".to_owned(),
            None => "Running".to_owned(),
            Some(done) => {
                let status = match &done.status {
                    RunStatus::Exited(code) => format!("Exit {code}"),
                    RunStatus::Signaled(signal) => format!("Killed by signal {signal}"),
                    RunStatus::Stopped => "Stopped".to_owned(),
                    RunStatus::Failed(reason) => return reason.clone(),
                };
                format!("{status} · {}", duration_label(done.duration))
            }
        };
        let shown = self.shown_lines();
        if self.total_lines > shown {
            text.push_str(&format!(" · last {shown} of {} lines", self.total_lines));
        }
        text
    }
}

impl ChatViewState {
    pub(crate) fn command_running(&self) -> bool {
        self.runs.values().any(CommandRun::running)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RunButton {
    Run,
    /// Another command is running in the chat.
    Waiting,
    Stop,
}

#[derive(Clone, Copy)]
pub(crate) struct Offer {
    pub enabled: bool,
    /// The block can no longer grow.
    pub complete: bool,
    pub archived: bool,
    /// A command is running in the chat.
    pub busy: bool,
}

pub(crate) fn run_button(running: bool, offer: Offer) -> Option<RunButton> {
    if running {
        // Even with the setting off, a running command stays stoppable.
        Some(RunButton::Stop)
    } else if !offer.enabled || !offer.complete || offer.archived {
        None
    } else if offer.busy {
        Some(RunButton::Waiting)
    } else {
        Some(RunButton::Run)
    }
}

/// A code block the view treats as a command.
pub(crate) struct RunBlock {
    pub candidate: Candidate,
    pub button: Option<RunButton>,
}

impl ChatsView {
    fn chat_archived(&self, chat: Uuid) -> bool {
        self.chats
            .iter()
            .any(|c| c.id == chat && c.archived_at.is_some())
    }

    /// The command blocks among `blocks`, the displayed parse of message `message`, each
    /// with its block position.
    pub(crate) fn run_blocks(
        &mut self,
        chat: Uuid,
        message: Uuid,
        blocks: &[MarkdownBlock],
    ) -> Vec<(usize, RunBlock)> {
        let enabled = self.app_settings.run_commands_enabled;
        let shortened = self.showing_shortened(message);
        let archived = self.chat_archived(chat);
        let Some(state) = self.states.get_mut(&chat) else {
            return Vec::new();
        };
        if !enabled && state.runs.is_empty() {
            return Vec::new();
        }
        // Delegated reports are shown as messages of their own, and offer nothing.
        let Some(source) = state
            .messages
            .iter()
            .find(|m| m.id == message && m.role == MessageRole::Assistant)
        else {
            return Vec::new();
        };
        let displayed = candidates(message, blocks);
        if displayed.is_empty() {
            return Vec::new();
        }
        // The command always comes from the original text.
        let original = if shortened {
            match state.run_sources.get(&message) {
                Some((body, found)) if *body == source.body => found.clone(),
                _ => {
                    let found: Arc<[Candidate]> =
                        candidates(message, &parse_markdown(&source.body)).into();
                    state
                        .run_sources
                        .insert(message, (source.body.clone(), found.clone()));
                    found
                }
            }
        } else {
            displayed.as_slice().into()
        };
        let busy = state.command_running();
        let idle = state.activity.is_none();
        displayed_candidates(&original, &displayed)
            .into_iter()
            .map(|(block, candidate)| {
                let running = state
                    .runs
                    .get(&candidate.key)
                    .is_some_and(CommandRun::running);
                let button = run_button(
                    running,
                    Offer {
                        enabled,
                        complete: !candidate.last || idle,
                        archived,
                        busy,
                    },
                );
                (block, RunBlock { candidate, button })
            })
            .collect()
    }

    pub(crate) fn run_command(
        &mut self,
        chat: Uuid,
        candidate: &Candidate,
        cx: &mut Context<Self>,
    ) {
        if !self.app_settings.run_commands_enabled
            || self.navigation_pending.contains(&chat)
            || self.chat_archived(chat)
        {
            return;
        }
        let Some(state) = self
            .states
            .get(&chat)
            .filter(|s| s.loaded && !s.command_running())
        else {
            return;
        };
        let folder = effective_workspace(
            &self.services.launch_folder,
            &state.preferences,
            &self.projects,
        );
        self.runs_started += 1;
        let id = self.runs_started;
        let key = candidate.key;
        let input = cx.new(Composer::new_single_line);
        input.update(cx, |editor, _| {
            editor.set_placeholder("Type an answer and press Return");
            editor.set_font_size(13.);
        });
        cx.subscribe(&input, |_, _, _: &composer::Changed, cx| cx.notify())
            .detach();
        cx.subscribe(&input, move |this, _, _: &composer::Submitted, cx| {
            this.type_into_command(chat, key, cx)
        })
        .detach();
        let mut run = CommandRun {
            id,
            command: candidate.command.clone(),
            folder: PathBuf::new(),
            handle: None,
            input,
            started: Instant::now(),
            finished: None,
            stopping: false,
            tail: String::new(),
            total_lines: 0,
            line_mode: true,
            width: px(0.),
            unmeasured: false,
            expanded: false,
            delivery: Delivery::Unsent,
            scroll: ScrollHandle::new(),
        };
        match folder {
            Ok(folder) => {
                run.folder = folder.clone();
                let (events, mut received) = mpsc::unbounded_channel();
                run.handle = Some(self.services.runner.start(
                    RunRequest {
                        command: run.command.clone(),
                        folder,
                    },
                    events,
                ));
                let sender = self.sender.clone();
                self.services.runtime.spawn(async move {
                    while let Some(event) = received.recv().await {
                        if sender.send(UiEvent::Command(chat, key, id, event)).is_err() {
                            break;
                        }
                    }
                });
            }
            Err(error) => {
                run.finished = Some(Finished {
                    status: RunStatus::Failed(error.to_string()),
                    duration: Duration::ZERO,
                    text: String::new(),
                });
            }
        }
        if let Some(state) = self.states.get_mut(&chat) {
            state.runs.insert(key, run);
        }
        self.remeasure_run(chat, key.message);
        self.benchmark_command_event(chat, "started", serde_json::Value::Null);
        cx.notify();
    }

    /// A row outside the viewport keeps its old height until told otherwise.
    fn remeasure_run(&mut self, chat: Uuid, message: Uuid) {
        let Some(state) = self.states.get_mut(&chat) else {
            return;
        };
        if let Some(index) = state.messages.iter().position(|m| m.id == message) {
            state.list.remeasure_items(index..index + 1);
            if state.follow {
                state.list.scroll_to(ListOffset {
                    item_ix: state.messages.len(),
                    offset_in_item: px(0.),
                });
            }
        }
    }

    /// Change a run, and remeasure its row if the panel's height changed.
    fn update_run<T>(
        &mut self,
        chat: Uuid,
        key: RunKey,
        change: impl FnOnce(&mut CommandRun) -> T,
    ) -> Option<T> {
        let run = self.states.get_mut(&chat)?.runs.get_mut(&key)?;
        let before = run.shape();
        let result = change(run);
        if run.shape() != before {
            self.remeasure_run(chat, key.message);
        }
        Some(result)
    }

    fn current_run(&self, chat: Uuid, key: RunKey, id: u64) -> bool {
        self.states
            .get(&chat)
            .and_then(|s| s.runs.get(&key))
            .is_some_and(|r| r.id == id)
    }

    pub(super) fn command_event(
        &mut self,
        chat: Uuid,
        key: RunKey,
        id: u64,
        event: RunEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.current_run(chat, key, id) {
            return;
        }
        match event {
            RunEvent::Started => {
                self.update_run(chat, key, |run| run.started = Instant::now());
            }
            RunEvent::Output {
                tail,
                total_lines,
                line_mode,
            } => {
                self.update_run(chat, key, |run| {
                    run.unmeasured |= run.tail != tail;
                    run.tail = tail;
                    run.total_lines = total_lines;
                    run.line_mode = line_mode;
                });
            }
            RunEvent::Exited { status, text } => {
                let send = matches!(status, RunStatus::Exited(_) | RunStatus::Signaled(_));
                self.benchmark_command_event(
                    chat,
                    "finished",
                    serde_json::json!({"status":status_label(&status),"bytes":text.len()}),
                );
                self.update_run(chat, key, |run| {
                    run.handle = None;
                    run.finished = Some(Finished {
                        status,
                        duration: run.started.elapsed(),
                        text,
                    });
                });
                if send {
                    self.send_result(chat, key, cx);
                }
                // The transcript of a closed chat was kept only for the running command.
                if !self.session.open_tabs.contains(&chat.to_string())
                    && self.management != Some(ManagementView::Archive(Some(chat)))
                {
                    self.release_transcript(chat, cx);
                }
            }
        }
    }

    /// Queue the result of a finished command as the user's next message. It waits its
    /// turn like any other message and never steers.
    pub(crate) fn send_result(&mut self, chat: Uuid, key: RunKey, cx: &mut Context<Self>) {
        let Some((id, text)) = self
            .update_run(chat, key, |run| {
                if !run.sendable() {
                    return None;
                }
                let done = run.finished.as_ref()?;
                let text = result_message(
                    &run.command,
                    &run.folder,
                    &done.status,
                    done.duration,
                    &done.text,
                );
                run.delivery = Delivery::Sending;
                Some((run.id, text))
            })
            .flatten()
        else {
            return;
        };
        let queue = self.services.queue.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = queue
                .enqueue(EnqueueInput {
                    chat_id: chat,
                    draft: Draft {
                        text,
                        ..Default::default()
                    },
                })
                .await;
            let _ = sender.send(UiEvent::CommandResultQueued(
                chat,
                key,
                id,
                result.map_err(|e| e.to_string()),
            ));
        });
        cx.notify();
    }

    pub(super) fn command_result_queued(
        &mut self,
        chat: Uuid,
        key: RunKey,
        id: u64,
        result: Result<(), String>,
    ) {
        if !self.current_run(chat, key, id) {
            return;
        }
        self.benchmark_command_event(
            chat,
            "result_queued",
            serde_json::json!({"ok":result.is_ok(),"error":result.as_ref().err()}),
        );
        self.update_run(chat, key, |run| match result {
            Ok(()) => {
                run.delivery = Delivery::Sent;
                if let Some(done) = &mut run.finished {
                    done.text = String::new();
                }
            }
            // The output stays, and can be sent again.
            Err(error) => run.delivery = Delivery::Failed(error),
        });
    }

    pub(crate) fn stop_command(&mut self, chat: Uuid, key: RunKey, cx: &mut Context<Self>) {
        self.update_run(chat, key, |run| {
            if let Some(handle) = &run.handle {
                run.stopping = true;
                handle.stop();
            }
        });
        cx.notify();
    }

    /// Answer a yes-or-no prompt. A prompt reading single keys gets the key alone, so that
    /// no newline is left over for whatever asks next.
    pub(crate) fn answer_command(&mut self, chat: Uuid, key: RunKey, yes: bool) {
        self.update_run(chat, key, |run| {
            if let Some(handle) = &run.handle {
                let mut keys = vec![if yes { b'y' } else { b'n' }];
                if run.line_mode {
                    keys.push(b'\n');
                }
                handle.send_input(keys);
            }
        });
    }

    /// Press a key for a prompt or picker that reads them.
    pub(crate) fn press_command_key(&mut self, chat: Uuid, key: RunKey, pressed: TerminalKey) {
        self.update_run(chat, key, |run| {
            if let Some(handle) = &run.handle {
                handle.press(pressed);
            }
        });
    }

    pub(crate) fn type_into_command(&mut self, chat: Uuid, key: RunKey, cx: &mut Context<Self>) {
        let Some(run) = self.states.get(&chat).and_then(|s| s.runs.get(&key)) else {
            return;
        };
        let Some(handle) = &run.handle else {
            return;
        };
        let mut line = run.input.read(cx).content();
        // Raw-mode prompts expect the carriage return that the Return key sends.
        line.push(if run.line_mode { '\n' } else { '\r' });
        handle.send_input(line.into_bytes());
        run.input.clone().update(cx, |editor, cx| editor.reset(cx));
        cx.notify();
    }

    /// Kill the process groups of a chat's commands before returning.
    pub(super) fn kill_chat_commands(&self, chat: Uuid) {
        for run in self
            .states
            .get(&chat)
            .into_iter()
            .flat_map(|s| s.runs.values())
        {
            if let Some(handle) = &run.handle {
                handle.kill();
            }
        }
    }

    /// For app quit: commands must not outlive the app.
    pub fn kill_commands(&self) {
        for chat in self.states.keys() {
            self.kill_chat_commands(*chat);
        }
    }

    fn toggle_run_output(&mut self, chat: Uuid, key: RunKey, cx: &mut Context<Self>) {
        self.update_run(chat, key, |run| {
            run.expanded = !run.expanded;
            run.unmeasured = true;
        });
        cx.notify();
    }

    pub(crate) fn render_run_button(
        &self,
        chat: Uuid,
        block: &RunBlock,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let button = block.button?;
        let key = block.candidate.key;
        let (name, label, tooltip) = match button {
            RunButton::Run => ("play", "Run", "Run this command in the chat's folder"),
            RunButton::Waiting => ("play", "Run", "Another command is running in this chat"),
            RunButton::Stop => ("stop", "Stop", "Stop the command"),
        };
        let waiting = button == RunButton::Waiting;
        let candidate = block.candidate.clone();
        Some(
            compact_button(
                element_id("run-command", format!("{}:{}", key.message, key.name())),
                "",
            )
            .flex()
            .items_center()
            .gap_1()
            .py_0()
            .text_size(px(12.))
            .text_color(rgb(MUTED))
            .child(icon(name).size(px(11.)).text_color(rgb(MUTED)))
            .child(label)
            .tooltip(hint(tooltip))
            .debug_selector(move || format!("run-button-{label}"))
            .when(waiting, |b| b.opacity(0.4).tab_stop(false).cursor_default())
            .when(!waiting, |b| {
                b.on_click(cx.listener(move |this, _, _, cx| {
                    if button == RunButton::Stop {
                        this.stop_command(chat, key, cx);
                    } else {
                        this.run_command(chat, &candidate, cx);
                    }
                }))
            })
            .into_any_element(),
        )
    }

    /// Panels for runs of `message` that none of the displayed blocks in `shown` carries,
    /// as when the shortened text leaves a block out. A running command must always have
    /// its Stop button, and an unsent result its way to be sent.
    pub(crate) fn render_hidden_runs(
        &mut self,
        chat: Uuid,
        message: Uuid,
        shown: &[(usize, RunBlock)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(state) = self.states.get(&chat) else {
            return Vec::new();
        };
        let mut hidden: Vec<_> = state
            .runs
            .iter()
            .filter(|(key, run)| {
                key.message == message
                    && (run.running() || run.sendable())
                    && !shown.iter().any(|(_, block)| block.candidate.key == **key)
            })
            .map(|(key, run)| {
                let block = RunBlock {
                    candidate: Candidate {
                        block: 0,
                        key: *key,
                        command: run.command.clone(),
                        last: false,
                    },
                    button: run.running().then_some(RunButton::Stop),
                };
                (run.id, block)
            })
            .collect();
        hidden.sort_by_key(|(id, _)| *id);
        hidden
            .into_iter()
            .map(|(_, block)| {
                let button = self.render_run_button(chat, &block, cx);
                let panel = self.render_run_panel(chat, block.candidate.key, window, cx);
                div()
                    .w_full()
                    .min_w(px(0.))
                    .mt(px(10.))
                    .rounded_lg()
                    .border_1()
                    .border_color(quiet_border())
                    .bg(rgb(PANEL))
                    .child(
                        row()
                            .px_3()
                            .h(px(30.))
                            .justify_between()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .font_family("Menlo")
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(block.candidate.command),
                            )
                            .children(button),
                    )
                    .children(panel)
                    .into_any_element()
            })
            .collect()
    }

    /// The output panel under a command block, if it has been run.
    pub(crate) fn render_run_panel(
        &mut self,
        chat: Uuid,
        key: RunKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let archived = self.chat_archived(chat);
        let run = self.states.get_mut(&chat)?.runs.get_mut(&key)?;
        if run.unmeasured {
            run.width = widest(run.shown(), run.width, window);
            run.unmeasured = false;
        }
        let name = format!("{}:{}", key.message, key.name());
        let running = run.running();
        let failed = run
            .finished
            .as_ref()
            .is_some_and(|f| !matches!(f.status, RunStatus::Exited(0) | RunStatus::Stopped));
        let mut header = row()
            .px_3()
            .min_h(px(28.))
            .text_size(px(11.))
            .text_color(rgb(if failed { DANGER } else { MUTED }));
        if running {
            let dot = div()
                .size(px(6.))
                .flex_shrink_0()
                .rounded_full()
                .bg(rgb(ACCENT));
            header = header.child(
                dot.with_animation(
                    element_id("run-pulse", &name),
                    Animation::new(Duration::from_millis(1200))
                        .repeat_synced()
                        .with_max_fps(20.),
                    |dot, phase| {
                        dot.opacity(0.4 + 0.6 * ((phase * std::f32::consts::TAU).cos() + 1.) / 2.)
                    },
                ),
            );
        }
        header = header.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .child(run.status_text()),
        );
        let small = |id: &'static str, label: &'static str| {
            compact_button(element_id(id, &name), label)
                .flex_shrink_0()
                .py_0()
                .text_size(px(12.))
                .text_color(rgb(MUTED))
        };
        let expandable = !running && run.tail.split('\n').count() > SHOWN_LINES;
        let expanded = run.expanded;
        match run.delivery {
            Delivery::Sending => header = header.child("Sending…"),
            Delivery::Sent => header = header.child("Sent to chat"),
            _ => {}
        }
        let sendable = run.sendable() && !archived;
        let failure = match &run.delivery {
            Delivery::Failed(error) => Some(format!("The result was not sent: {error}")),
            _ => None,
        };
        let tail = run.shown().to_owned();
        let width = run.width;
        let scroll = run.scroll.clone();
        let input = run.input.clone();
        // A terminal reading lines would only echo the arrows into the line.
        let arrows = !run.line_mode;
        if expandable {
            header = header.child(
                small(
                    "run-expand",
                    if expanded { "Show less" } else { "Show more" },
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_run_output(chat, key, cx))),
            );
        }
        if sendable {
            header = header.child(
                small("run-send", "Send to chat")
                    .on_click(cx.listener(move |this, _, _, cx| this.send_result(chat, key, cx))),
            );
        }
        let mut panel = div()
            .debug_selector(|| "run-panel".into())
            .w_full()
            .min_w(px(0.))
            .border_t_1()
            .border_color(quiet_border())
            .child(header);
        if let Some(failure) = failure {
            panel = panel.child(
                div()
                    .px_3()
                    .pb_1()
                    .text_size(px(12.))
                    .text_color(rgb(DANGER))
                    .child(failure),
            );
        }
        if !tail.is_empty() {
            // Its own selection: the message's shared selection covers only the reply.
            let text = self.text_view(
                chat,
                (key.message, format!("run-{}", key.name())),
                tail,
                vec![],
                vec![],
                cx,
            );
            panel = panel.child(
                horizontal_scroller(element_id("run-scroll", &name), &scroll)
                    .px_3()
                    .pb_2()
                    .child(
                        div()
                            .w(width + px(12.))
                            .font_family("Menlo")
                            .text_size(px(FONT_SIZE))
                            .line_height(px(LINE_HEIGHT))
                            .whitespace_nowrap()
                            .child(text),
                    ),
            );
        }
        if running {
            let press = |id: &'static str, label: &'static str, pressed: TerminalKey| {
                small(id, label).debug_selector(move || id.into()).on_click(
                    cx.listener(move |this, _, _, _| this.press_command_key(chat, key, pressed)),
                )
            };
            let up = arrows.then(|| press("run-up", "Up", TerminalKey::Up));
            let down = arrows.then(|| press("run-down", "Down", TerminalKey::Down));
            let enter =
                press("run-enter", "Enter", TerminalKey::Enter).tooltip(hint("Press Return"));
            panel = panel.child(
                row()
                    .flex_wrap()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(quiet_border())
                    .child(
                        small("run-yes", "Yes")
                            .debug_selector(|| "run-yes".into())
                            .tooltip(hint("Answer y"))
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.answer_command(chat, key, true)
                            })),
                    )
                    .child(small("run-no", "No").tooltip(hint("Answer n")).on_click(
                        cx.listener(move |this, _, _, _| this.answer_command(chat, key, false)),
                    ))
                    .children(up)
                    .children(down)
                    .child(enter)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.))
                            .px_2()
                            .rounded_md()
                            .bg(rgb(COMPOSER))
                            .debug_selector(|| "run-input".into())
                            .child(input),
                    ),
            );
        }
        Some(panel.into_any_element())
    }
}

/// The width of the widest line, at least `known`. Menlo is monospaced, so only lines with
/// other characters that could be wider are shaped.
fn widest(text: &str, known: Pixels, window: &mut Window) -> Pixels {
    let mut style = window.text_style();
    style.font_family = "Menlo".into();
    let shaped = |line: &str| {
        window
            .text_system()
            .shape_line(
                line.to_owned().into(),
                px(FONT_SIZE),
                &[style.to_run(line.len())],
                None,
            )
            .width
    };
    let advance = shaped("M");
    text.split('\n').fold(known, |widest, line| {
        if line.is_ascii() {
            widest.max(advance * line.len() as f32)
        } else if advance * (2 * line.chars().count()) as f32 > widest {
            widest.max(shaped(line))
        } else {
            widest
        }
    })
}
