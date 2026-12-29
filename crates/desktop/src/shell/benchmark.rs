//! Drives existing UI handlers and records semantic events only in explicit benchmark mode.
use super::{
    panes::{Axis, Layout},
    *,
};
use crate::{
    benchmark::{EventLog, Session},
    markdown::parse_markdown,
    run::{Candidate, candidates},
};
use serde_json::{Value, json};

pub(super) struct State {
    log: Arc<EventLog>,
    ready: bool,
    submitted: bool,
    first_content: bool,
    completion: Option<Uuid>,
    frame_pending: Option<Value>,
    frame_scheduled: bool,
    /// A browser command that needs the window; run on the next frame.
    browser_request: Option<Value>,
    /// The window is still to be kept above other windows.
    float_window: bool,
}

/// macOS stops drawing a covered window, which stalls a scenario that waits for frames.
/// Keeps `window` above other apps' windows, on every space.
#[cfg(target_os = "macos")]
fn float_window(window: &Window) -> bool {
    use objc2_app_kit::{NSFloatingWindowLevel, NSView, NSWindowCollectionBehavior};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return false;
    };
    // SAFETY: GPUI's window handle points at its live content NSView, and a view is
    // only rendered on the main thread.
    let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let Some(window) = view.window() else {
        return false;
    };
    window.setLevel(NSFloatingWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    true
}

#[cfg(not(target_os = "macos"))]
fn float_window(_: &Window) -> bool {
    false
}

impl ChatsView {
    #[cfg(target_os = "macos")]
    pub(super) fn benchmark_memory_reclaimed(&self, elapsed: Duration) {
        if let Some(benchmark) = &self.benchmark {
            benchmark.log.emit(
                "memory_reclaimed",
                json!({"allocator":"mimalloc-v2", "elapsed_ms":elapsed.as_secs_f64() * 1000.}),
            );
        }
    }

    /// Browser pane milestones, for the browser memory scenario.
    pub(super) fn benchmark_browser(&self, event: &str, _cx: &mut Context<Self>) {
        if let Some(benchmark) = &self.benchmark {
            let annotations: usize = self.states.values().map(|s| s.annotations.len()).sum();
            benchmark.log.emit(
                &format!("browser_{event}"),
                json!({"open":self.browser.is_open(),"annotations":annotations}),
            );
        }
    }

    /// Command run milestones, for the commands scenario.
    pub(super) fn benchmark_command_event(&self, chat: Uuid, event: &str, detail: Value) {
        if let Some(benchmark) = &self.benchmark {
            benchmark.log.emit(
                &format!("command_{event}"),
                json!({"chat_id":chat.to_string(),"detail":detail}),
            );
        }
    }

    /// The `index`th command block of the replies in the active chat.
    fn benchmark_candidate(&self, index: usize) -> Option<(Uuid, Candidate)> {
        let chat = self.panes.active()?;
        let candidate = self
            .states
            .get(&chat)?
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::Assistant)
            .flat_map(|m| candidates(m.id, &parse_markdown(&m.body)))
            .nth(index)?;
        Some((chat, candidate))
    }

    /// Press Run, Stop or Send to chat on a command block, for the commands scenario.
    fn benchmark_run_command(&mut self, command: &Value, cx: &mut Context<Self>) {
        let index = command["index"].as_u64().unwrap_or(0) as usize;
        let accepted = match self.benchmark_candidate(index) {
            None => false,
            Some((chat, candidate)) => {
                let key = candidate.key;
                match command["command"].as_str() {
                    Some("run_command") => self.run_command(chat, &candidate, cx),
                    Some("stop_command") => self.stop_command(chat, key, cx),
                    _ => self.send_result(chat, key, cx),
                }
                self.states
                    .get(&chat)
                    .is_some_and(|s| s.runs.contains_key(&key))
            }
        };
        if !accepted && let Some(benchmark) = &self.benchmark {
            benchmark.log.emit(
                "error",
                json!({"message":"no such benchmark command","request":command["id"]}),
            );
        }
    }

    pub(crate) fn attach_benchmark(&mut self, session: Session, cx: &mut Context<Self>) {
        let Session {
            log,
            mut commands,
            keep_window_visible,
        } = session;
        self.benchmark = Some(State {
            log,
            ready: false,
            submitted: false,
            first_content: false,
            completion: None,
            frame_pending: None,
            frame_scheduled: false,
            browser_request: None,
            float_window: keep_window_visible,
        });
        cx.spawn(async move |this, cx| {
            while let Some(command) = commands.recv().await {
                if this
                    .update(cx, |this, cx| this.benchmark_command(command, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn benchmark_command(&mut self, command: Value, cx: &mut Context<Self>) {
        let Some(benchmark) = self.benchmark.as_mut() else {
            return;
        };
        let request = command["id"].clone();
        match command["command"].as_str() {
            Some("quit") => {
                benchmark.log.emit("quitting", json!({}));
                cx.quit();
            }
            Some("send") if benchmark.ready && !benchmark.submitted => {
                benchmark.submitted = true;
                let Some(id) = self.panes.active() else {
                    return;
                };
                benchmark.log.emit(
                    "submitted",
                    json!({"chat_id":id.to_string(),"request":request}),
                );
                self.send(id, cx);
                if !self.states.get(&id).is_some_and(|s| s.enqueue_pending) {
                    self.benchmark.as_ref().unwrap().log.emit(
                        "error",
                        json!({"message":"UI rejected benchmark send",
                        "details":self.states.get(&id).and_then(|s| s.error.clone())}),
                    );
                }
            }
            Some("open") => {
                let id = command["chat_id"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok());
                if let Some(id) = id.filter(|id| self.chats.iter().any(|chat| chat.id == *id)) {
                    self.open_chat(id, None, cx);
                    self.benchmark.as_mut().unwrap().frame_pending =
                        Some(json!({"request":request,"action":"open","chat_id":id.to_string()}));
                } else {
                    self.benchmark
                        .as_ref()
                        .unwrap()
                        .log
                        .emit("error", json!({"message":"unknown benchmark chat"}));
                }
            }
            Some("close") => {
                if let Some(id) = self.panes.active() {
                    self.close_tab(id, cx);
                }
                let benchmark = self.benchmark.as_mut().unwrap();
                benchmark.log.emit("tab_closed", json!({
                    "request": request,
                    "transcript_bytes": self.states.values().flat_map(|s| &s.messages).map(|m| m.body.len()).sum::<usize>(),
                    "answer_cache_bytes": self.rewriting.sources.values().map(String::len).sum::<usize>(),
                }));
                benchmark.frame_pending = Some(json!({"request":request,"action":"close"}));
            }
            Some("run_command" | "stop_command" | "send_result") => {
                self.benchmark_run_command(&command, cx);
            }
            Some("browser_open" | "browser_close" | "divider") => {
                benchmark.browser_request = Some(command);
            }
            Some("browser_annotate") => {
                let comment = command["comment"].as_str().unwrap_or("Benchmark note");
                let rect = ["x", "y", "w", "h"].map(|key| command[key].as_f64().unwrap_or(0.));
                let area = command["kind"] == "area";
                if !self.browser_automate(area, rect, comment) {
                    self.benchmark
                        .as_ref()
                        .unwrap()
                        .log
                        .emit("error", json!({"message":"browser is not open"}));
                }
            }
            Some("browser_focus_check") => {
                let log = &self.benchmark.as_ref().unwrap().log;
                match self.browser_focus_check() {
                    Some((before, after)) => log.emit(
                        "browser_focus",
                        json!({"page_focused_before":before,"page_focused_after_gpui_click":after}),
                    ),
                    None => log.emit("error", json!({"message":"browser is not open"})),
                }
            }
            Some("split") => {
                let axis = if command["axis"] == "column" {
                    Axis::Column
                } else {
                    Axis::Row
                };
                self.split_pane(axis, cx);
                self.benchmark.as_mut().unwrap().frame_pending =
                    Some(json!({"request":request,"action":"split"}));
            }
            Some("unsplit") => {
                if matches!(self.panes.root(), Layout::Split(_)) {
                    self.close_pane(self.panes.focused(), cx);
                }
                self.benchmark.as_mut().unwrap().frame_pending =
                    Some(json!({"request":request,"action":"unsplit"}));
            }
            Some("scroll_step") => {
                if let Some(state) = self.panes.active().and_then(|id| self.states.get_mut(&id)) {
                    state.follow = false;
                    let distance = if command["back"] == true { -96. } else { 96. };
                    state.list.scroll_by(px(distance));
                }
                self.benchmark.as_mut().unwrap().frame_pending =
                    Some(json!({"request":request,"action":"scroll_step"}));
            }
            Some("scroll") => {
                if let Some(state) = self.panes.active().and_then(|id| self.states.get_mut(&id)) {
                    let index = if command["end"] == true {
                        state.messages.len()
                    } else {
                        0
                    };
                    state.follow = command["end"] == true;
                    state.list.scroll_to(ListOffset {
                        item_ix: index,
                        offset_in_item: px(0.),
                    });
                }
                self.benchmark.as_mut().unwrap().frame_pending =
                    Some(json!({"request":request,"action":"scroll"}));
            }
            _ => benchmark.log.emit(
                "error",
                json!({"message":"invalid benchmark command or state","request":request}),
            ),
        }
        cx.notify();
    }

    pub(super) fn benchmark_event(&mut self, event: &UiEvent) {
        let Some(benchmark) = self.benchmark.as_mut() else {
            return;
        };
        match event {
            UiEvent::Queue(QueueEvent::Started(id)) => benchmark
                .log
                .emit("execution_started", json!({"chat_id":id.to_string()})),
            UiEvent::Queue(QueueEvent::Conversation(
                ConversationEvent::AssistantDelta { delta: text, .. }
                | ConversationEvent::AssistantSnapshot { text, .. },
            )) if !text.is_empty() && !benchmark.first_content => {
                benchmark.first_content = true;
                benchmark.log.emit("first_content", json!({}));
            }
            UiEvent::Queue(QueueEvent::Finished(id, result)) => {
                let error = result.as_ref().err().map(ToString::to_string);
                benchmark.log.emit(
                    "execution_finished",
                    json!({"chat_id":id.to_string(),"ok":result.is_ok(),"error":error}),
                );
                if result.is_ok() {
                    benchmark.completion = Some(*id);
                } else {
                    benchmark.log.emit(
                        "error",
                        json!({"message":"execution failed","details":error}),
                    );
                }
            }
            UiEvent::StorageError(error) => {
                benchmark
                    .log
                    .emit("error", json!({"message":error.to_string()}));
            }
            UiEvent::Queue(QueueEvent::Error(_, error)) => benchmark
                .log
                .emit("error", json!({"message":error.to_string()})),
            _ => {}
        }
    }

    // Dispatch through the window after rendering, when the view can be borrowed by
    // its normal hit testing and mouse handlers. Only target the synthetic app window.
    fn benchmark_divider(&self, request: Value, window: &Window, cx: &mut Context<Self>) {
        use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
        let viewport = window.viewport_size();
        let delta = request["delta"].as_i64().unwrap_or_default().clamp(-64, 64) as f32;
        let position = if self.browser_is_open() {
            let (center, _) = self.benchmark_browser_divider(window);
            gpui::point(px(center + delta), viewport.height * 0.5)
        } else if let Layout::Split(split) = self.panes.root()
            && let Some(bounds) = self.split_bounds.get(&split.id)
        {
            let mut point = bounds.center();
            // Each split reserves seven pixels for the divider.
            let offset = |size: gpui::Pixels| (size - px(7.)) * split.ratio + px(3.5 + delta);
            match split.axis {
                Axis::Row => point.x = bounds.left() + offset(bounds.size.width),
                Axis::Column => point.y = bounds.top() + offset(bounds.size.height),
            }
            point
        } else {
            self.benchmark
                .as_ref()
                .unwrap()
                .log
                .emit("error", json!({"message":"no visible divider"}));
            return;
        };
        let button = MouseButton::Left;
        let event = match request["phase"].as_str() {
            Some("down") => PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                click_count: 1,
                ..Default::default()
            }),
            Some("up") => PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                click_count: 1,
                ..Default::default()
            }),
            phase => PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: (phase == Some("drag")).then_some(button),
                ..Default::default()
            }),
        };
        let weak = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            window.dispatch_event(event, cx);
            let _ = weak.update(cx, |this, cx| {
                this.benchmark.as_mut().unwrap().frame_pending =
                    Some(json!({"request":request["id"],"action":"divider"}));
                cx.notify();
            });
        });
    }

    pub(super) fn benchmark_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(benchmark) = self.benchmark.as_mut()
            && std::mem::take(&mut benchmark.float_window)
        {
            benchmark
                .log
                .emit("window_kept_visible", json!({"ok":float_window(window)}));
        }
        if let Some(request) = self
            .benchmark
            .as_mut()
            .and_then(|b| b.browser_request.take())
        {
            if request["command"] == "divider" {
                self.benchmark_divider(request, window, cx);
            } else if request["command"] == "browser_open" {
                self.open_browser_at(request["url"].as_str(), window, cx);
                if !self.browser_is_open() {
                    self.benchmark
                        .as_ref()
                        .unwrap()
                        .log
                        .emit("error", json!({"message":"browser did not open"}));
                }
            } else {
                self.close_browser(window, cx);
            }
        }
        let Some(benchmark) = self.benchmark.as_ref() else {
            return;
        };
        if benchmark.frame_scheduled {
            return;
        }
        if benchmark
            .completion
            .is_some_and(|id| self.panes.active() != Some(id))
        {
            benchmark.log.emit(
                "error",
                json!({"message":"completed benchmark chat is not the active view"}),
            );
            return;
        }
        let loaded = self
            .active()
            .is_none_or(|id| self.states.get(&id).is_some_and(|s| s.loaded));
        let provider_ready = matches!(
            self.provider_status.get(&Provider::Codex),
            Some(ProviderReadiness::Ready)
        );
        if !benchmark.ready && !provider_ready {
            if let Some(
                status @ (ProviderReadiness::Unavailable(_)
                | ProviderReadiness::Missing
                | ProviderReadiness::SignedOut),
            ) = self.provider_status.get(&Provider::Codex)
            {
                benchmark.log.emit(
                    "error",
                    json!({"message":format!("provider unavailable: {status:?}")}),
                );
            }
            return;
        }
        if loaded
            && (!benchmark.ready
                || benchmark.completion.is_some()
                || benchmark.frame_pending.is_some())
        {
            self.benchmark.as_mut().unwrap().frame_scheduled = true;
            cx.on_next_frame(window, |this, window, _| {
                let browser = this.browser_is_open().then(|| this.benchmark_browser_divider(window));
                let benchmark = this.benchmark.as_mut().unwrap();
                benchmark.frame_scheduled = false;
                if !benchmark.ready {
                    benchmark.ready = true;
                    benchmark.log.emit("ui_ready", json!({"chat_id":this.panes.active().map(|id|id.to_string())}));
                }
                if let Some(id) = benchmark.completion.take() {
                    let bytes: usize = this.states.get(&id).map(|s| s.messages.iter()
                        .filter(|m|m.role == MessageRole::Assistant).map(|m|m.body.len()).sum()).unwrap_or(0);
                    benchmark.log.emit("rendered_complete", json!({"chat_id":id.to_string(),"assistant_bytes":bytes,
                        "evidence":"GPUI callback after completed view frame; not a pixel assertion"}));
                }
                if let Some(mut data) = benchmark.frame_pending.take() {
                    data["active_chat_id"] = json!(this.panes.active().map(|id|id.to_string()));
                    if let Some(state) = this.panes.active().and_then(|id|this.states.get(&id)) {
                        data["message_count"] = json!(state.messages.len());
                        let offset = state.list.logical_scroll_top();
                        data["scroll_item"] = json!(offset.item_ix);
                        data["offset_px"] = json!(f32::from(offset.offset_in_item));
                        data["project_id"] = json!(state.preferences.project_id);
                    }
                    data["panes"] = json!(this.panes.panes().len());
                    if let Some((x, dragging)) = browser {
                        data["divider"] = json!(x);
                        data["dragging"] = json!(dragging);
                    } else if let Layout::Split(split) = this.panes.root() {
                        data["divider"] = json!(split.ratio);
                        data["dragging"] = json!(this.pane_resize.is_some());
                    }
                    benchmark.log.emit("view_rendered", data);
                }
            });
        }
    }
}
