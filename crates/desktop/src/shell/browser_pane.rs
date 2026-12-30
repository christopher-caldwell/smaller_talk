//! The opt-in browser pane beside the chat area, and the annotations it adds to drafts.
//!
//! The pane holds no WebKit object until it opens and drops all of them when it closes
//! (`browser::host::WebHost`). Annotations belong to the chat that was focused when they
//! were saved; they are part of that chat's unsent draft until it is sent.

use std::rc::Rc;

use super::*;
use crate::browser::{
    self, Annotation,
    host::{HostEvent, PageState, WebHost},
};

/// The narrowest the pane is dragged to while there is room for the chat as well.
const MIN_WIDTH: f32 = 240.;
/// Below this the toolbar puts Annotate on a row of its own, to keep the address readable.
const TWO_ROW_TOOLBAR_WIDTH: f32 = 360.;
/// Room the chat area keeps when the browser is resized.
const MIN_CHAT_WIDTH: f32 = 360.;
const THUMBNAIL: (usize, usize) = (160, 120);

const DIVIDER_WIDTH: f32 = 8.;

#[derive(Clone, Copy)]
struct DividerDrag {
    start_x: f32,
    displayed_width: f32,
}

impl DividerDrag {
    fn width(self, x: f32, limits: WidthLimits) -> f32 {
        limits.clamp(self.displayed_width + (self.start_x - x))
    }
}

/// How narrow and how wide the pane may be in the current window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct WidthLimits {
    min: f32,
    max: f32,
}

impl WidthLimits {
    /// `beside` is what the sidebar and the Changes panel take from the window. The chat
    /// keeps `MIN_CHAT_WIDTH`; in a window too small for both, neither side gets less than
    /// the other or than the pane's own minimum allows.
    fn new(window: f32, beside: f32) -> Self {
        let room = (window - beside - DIVIDER_WIDTH).max(0.);
        let max = (room - MIN_CHAT_WIDTH).max(MIN_WIDTH.min((room / 2.).floor()));
        Self {
            min: MIN_WIDTH.min(max),
            max,
        }
    }

    fn clamp(self, width: f32) -> f32 {
        width.clamp(self.min, self.max)
    }
}

#[test]
fn browser_divider_tracks_both_directions_without_a_grab_offset() {
    for x in [600., 604., 607.] {
        let drag = DividerDrag {
            start_x: x,
            displayed_width: 800.,
        };
        let limits = WidthLimits {
            min: MIN_WIDTH,
            max: 900.,
        };
        assert_eq!(drag.width(x, limits), 800.);
        assert_eq!(drag.width(x + 1., limits), 799.);
        assert_eq!(drag.width(x - 1., limits), 801.);
        assert_eq!(drag.width(x + 600., limits), MIN_WIDTH);
        assert_eq!(drag.width(x - 600., limits), 900.);
        assert_eq!(drag.width(x + 100., limits), 700.);
    }
}

#[test]
fn browser_width_leaves_the_chat_its_room_and_splits_what_is_too_small() {
    let limits = |window, beside| {
        let l = WidthLimits::new(window, beside);
        (l.min, l.max)
    };
    // Room for both minima: the chat keeps 360.
    assert_eq!(limits(1120., SIDEBAR_WIDTH), (240., 504.));
    assert_eq!(limits(900., SIDEBAR_WIDTH), (240., 284.));
    assert_eq!(limits(720., SIDEBAR_RAIL_WIDTH), (240., 304.));
    // The narrowest window: half each.
    assert_eq!(limits(480., SIDEBAR_RAIL_WIDTH), (212., 212.));
    // With the Changes panel open as well.
    assert_eq!(limits(1120., SIDEBAR_WIDTH + 420.), (222., 222.));
    assert_eq!(limits(0., SIDEBAR_WIDTH), (0., 0.));
    for window in (480..1600).step_by(7) {
        for beside in [SIDEBAR_RAIL_WIDTH, SIDEBAR_WIDTH] {
            let l = WidthLimits::new(window as f32, beside);
            let room = window as f32 - beside - DIVIDER_WIDTH;
            assert!(l.min <= l.max && l.max <= room);
            assert!(room - l.max >= MIN_CHAT_WIDTH.min(l.max));
        }
    }
}

fn discard_screenshot(path: PathBuf, preview: Option<PathBuf>) {
    let _ = std::fs::remove_file(path);
    if let Some(preview) = preview {
        let _ = std::fs::remove_file(preview);
    }
}

#[derive(Default)]
pub(crate) struct BrowserUi {
    host: Option<Rc<WebHost>>,
    _events: Option<gpui::Task<()>>,
    address: Option<Entity<Composer>>,
    page: PageState,
    annotating: bool,
    error: Option<String>,
    /// Width of the pane; zero until first shown.
    pub(super) width: f32,
    resize: Option<DividerDrag>,
    /// Marks whose screenshot is still being written.
    saving: std::collections::HashSet<String>,
    /// The chat whose annotation list is expanded in its composer.
    pub list_open: Option<Uuid>,
    /// The annotation being edited and its editor.
    editing: Option<(Uuid, String, Entity<Composer>)>,
    /// Which chat's annotations the page's pins show.
    pins_for: Option<Uuid>,
    /// GPUI's focused element at the last frame; a change moves keyboard focus off the page.
    gpui_focus: Option<gpui::FocusHandle>,
}

impl BrowserUi {
    pub fn is_open(&self) -> bool {
        self.host.is_some()
    }

    pub fn saving(&self) -> bool {
        !self.saving.is_empty()
    }

    #[cfg(test)]
    pub fn address(&self) -> &str {
        &self.page.url
    }

    #[cfg(test)]
    pub fn remember_address(&mut self, url: &str) {
        self.page.url = url.to_owned();
    }

    pub(super) fn clear_error(&mut self) {
        self.error = None;
    }

    /// Show `error` in the pane's notice bar.
    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }
}

impl ChatsView {
    pub(crate) fn browser_enabled(&self) -> bool {
        self.app_settings.browser_enabled && crate::browser::host::supported()
    }

    pub(super) fn toggle_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.is_open() {
            self.close_browser(window, cx);
        } else {
            self.open_browser(window, cx);
        }
    }

    pub(super) fn browser_is_open(&self) -> bool {
        self.browser.is_open()
    }

    /// Open the pane at `url` (used by the benchmark driver).
    pub(super) fn open_browser_at(
        &mut self,
        url: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = url {
            self.browser.page.url = url.to_owned();
        }
        self.open_browser(window, cx);
    }

    /// Save an annotation without the mouse, through the page script's own save path.
    pub(super) fn browser_automate(&mut self, area: bool, rect: [f64; 4], comment: &str) -> bool {
        let next = self.next_annotation_number();
        let Some(host) = &self.browser.host else {
            return false;
        };
        self.browser.annotating = true;
        host.set_annotating(true, next);
        host.automate(area, rect, comment);
        true
    }

    pub(super) fn open_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.browser_enabled() || self.browser.is_open() || self.panel_is_open() {
            return;
        }
        let start = if self.browser.page.url.is_empty() {
            browser::START_PAGE.to_owned()
        } else {
            self.browser.page.url.clone()
        };
        if let Err(error) = self.attach_host(&start, window, cx) {
            self.banner = Some(format!("Could not open browser: {error}"));
            cx.notify();
            return;
        }
        let address = self.browser.address.get_or_insert_with(|| {
            let editor = cx.new(Composer::new_single_line);
            editor.update(cx, |e, _| {
                e.set_placeholder("Search or enter address");
                e.set_font_size(13.);
            });
            cx.subscribe(&editor, |this, editor, _: &composer::Submitted, cx| {
                let text = editor.read(cx).content();
                if let (Some(url), Some(host)) =
                    (browser::address_to_url(&text), this.browser.host.as_ref())
                {
                    host.load(&url);
                    this.browser.error = None;
                }
                cx.notify();
            })
            .detach();
            editor
        });
        let blank = start == browser::START_PAGE;
        address.update(cx, |e, cx| e.set_content(shown_address(&start), window, cx));
        if blank {
            address.focus_handle(cx).focus(window, cx);
        }
        self.browser.pins_for = None;
        self.benchmark_browser("opened", cx);
        cx.notify();
    }

    /// Put a web view on `start` in the pane and listen to it. The caller sets up the toolbar.
    pub(super) fn attach_host(
        &mut self,
        start: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let host = WebHost::open(window, start, sender, self.benchmark.is_some())?;
        self.browser.host = Some(Rc::new(host));
        self.browser.error = None;
        self.browser.page = PageState {
            url: start.to_owned(),
            loading: true,
            ..Default::default()
        };
        // Ends by itself when the host (which owns the sender) is dropped.
        self.browser._events = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                if this
                    .update_in(cx, |this, window, cx| this.browser_event(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
        Ok(())
    }

    pub(super) fn close_browser(&mut self, window: &Window, cx: &mut Context<Self>) {
        // A panel's program is closed with its pane, and its address is never remembered.
        let was_panel = self.end_panel_session();
        if was_panel {
            self.browser.page.url.clear();
        }
        let Some(host) = self.browser.host.take() else {
            return;
        };
        if let Err(error) = host.detach(window) {
            let cleanup = format!("Browser surface cleanup failed: {error}");
            self.banner = Some(match self.banner.take() {
                Some(previous) => format!("{previous}. {cleanup}"),
                None => cleanup,
            });
        }
        self.browser._events = None;
        self.browser.annotating = false;
        self.browser.resize = None;
        self.browser.pins_for = None;
        // Close discards the page but remembers its address (in memory only), so the next
        // open reloads it.
        self.browser.page = PageState {
            url: if was_panel {
                String::new()
            } else {
                std::mem::take(&mut self.browser.page.url)
            },
            ..Default::default()
        };
        self.browser.error = None;
        // The address editor is ours, not WebKit's, but nothing needs it while closed.
        self.browser.address = None;
        self.focus_composer = true;
        self.benchmark_browser("closed", cx);
        cx.notify();
    }

    fn browser_event(&mut self, event: HostEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.browser.host.clone() else {
            return;
        };
        match event {
            HostEvent::Committed => {
                // The blank start page would only paint the pane white.
                let url = host.state().url;
                if !url.is_empty() && url != crate::browser::START_PAGE {
                    host.mark_committed();
                }
            }
            HostEvent::Navigated => {
                let page = host.state();
                if page.url != self.browser.page.url
                    && let Some(address) = &self.browser.address
                    && !address.focus_handle(cx).is_focused(window)
                {
                    let url = shown_address(&page.url);
                    address.update(cx, |e, cx| e.set_content(url, window, cx));
                }
                if !page.loading {
                    self.browser.error = self.browser.error.take().filter(|_| page.url.is_empty());
                }
                self.browser.page = page;
            }
            HostEvent::Loaded => {
                // A new document has no overlay; put it back if the mode is on.
                self.browser.pins_for = None;
                if self.browser.annotating {
                    host.set_annotating(true, self.next_annotation_number());
                }
                self.benchmark_browser("loaded", cx);
            }
            HostEvent::Failed(error) => self.browser.error = Some(error),
            HostEvent::Annotation(body) => self.annotation_saved(&host, &body, cx),
            HostEvent::Snapshot(mark, result) => self.snapshot_taken(mark, result, cx),
        }
        cx.notify();
    }

    /// The number the active chat's next comment gets: one past the highest in use, so
    /// numbers are never shared and never change.
    fn next_annotation_number(&self) -> usize {
        self.active()
            .and_then(|id| self.states.get(&id))
            .and_then(|s| s.annotations.iter().map(|a| a.number).max())
            .map_or(1, |n| n + 1)
    }

    fn annotation_saved(&mut self, host: &WebHost, body: &str, cx: &mut Context<Self>) {
        // Only a comment the user just made in annotation mode counts. The script and its
        // handler are out of the page's reach; this is a second check.
        if !self.browser.annotating || self.panel_is_open() {
            self.browser.pins_for = None;
            return;
        }
        let Some(mut annotation) = Annotation::from_message(body) else {
            return;
        };
        let Some(id) = self.active().filter(|id| self.states.contains_key(id)) else {
            self.browser.error = Some("Open a chat to collect annotations.".into());
            host.sync_marks(&[], 1);
            return;
        };
        let next = self.next_annotation_number();
        let state = self.states.get_mut(&id).expect("checked above");
        // The pin is removed by the next sync, since the mark is not kept.
        self.browser.pins_for = None;
        if state.annotations.len() >= browser::MAX_ANNOTATIONS {
            self.browser.error = Some(format!(
                "A message can carry up to {} annotations. Send or delete some first.",
                browser::MAX_ANNOTATIONS
            ));
            return;
        }
        if annotation.number == 0
            || state
                .annotations
                .iter()
                .any(|a| a.number == annotation.number)
        {
            // The pin is relabelled by the next sync.
            annotation.number = next;
        } else {
            self.browser.pins_for = Some(id);
        }
        let mark = annotation.mark.clone();
        state.annotations.push(annotation);
        self.browser.saving.insert(mark.clone());
        host.snapshot(mark);
        self.benchmark_browser("annotated", cx);
    }

    fn snapshot_taken(
        &mut self,
        mark: String,
        result: Result<browser::image::Snapshot, String>,
        cx: &mut Context<Self>,
    ) {
        let slot = self.services.attachments.reserve_png();
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_spawn(async move {
                    let snapshot = result?;
                    let slot = slot.ok_or("Attachment storage is unavailable")?;
                    let (path, preview) = (slot.path.clone(), slot.preview_path.clone());
                    let written = snapshot
                        .write_png(&path, &preview, THUMBNAIL)
                        .and_then(|()| {
                            slot.into_attachment("Browser comment.png".into())
                                .map_err(|e| e.to_string())
                        });
                    if written.is_err() {
                        discard_screenshot(path, Some(preview));
                    }
                    written
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.browser.saving.remove(&mark);
                match written {
                    Ok(image) => {
                        if let Some(a) = this
                            .states
                            .values_mut()
                            .flat_map(|s| s.annotations.iter_mut())
                            .find(|a| a.mark == mark)
                        {
                            a.image = Some(image);
                        } else {
                            // Deleted while saving.
                            discard_screenshot(image.path, image.preview_path);
                        }
                    }
                    Err(error) => {
                        this.browser.error = Some(format!("Couldn’t save the screenshot: {error}"))
                    }
                }
                this.benchmark_browser("snapshot_saved", cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Make the page's pins match the focused chat's annotations.
    fn sync_pins(&mut self) {
        // A panel's page is not a browser page: no chat's comments are drawn on it.
        if self.panel_is_open() {
            return;
        }
        let Some(host) = &self.browser.host else {
            return;
        };
        let active = self.active();
        if self.browser.pins_for == active {
            return;
        }
        self.browser.pins_for = active;
        let annotations = active
            .and_then(|id| self.states.get(&id))
            .map(|s| s.annotations.as_slice())
            .unwrap_or_default();
        let keep: Vec<_> = annotations
            .iter()
            .map(|a| (a.mark.as_str(), a.number))
            .collect();
        host.sync_marks(&keep, self.next_annotation_number());
    }

    pub(super) fn delete_annotation(&mut self, id: Uuid, mark: &str, cx: &mut Context<Self>) {
        let Some(state) = self.states.get_mut(&id) else {
            return;
        };
        let Some(index) = state.annotations.iter().position(|a| a.mark == mark) else {
            return;
        };
        let removed = state.annotations.remove(index);
        if state.annotations.is_empty() && self.browser.list_open == Some(id) {
            self.browser.list_open = None;
        }
        if self
            .browser
            .editing
            .as_ref()
            .is_some_and(|(_, m, _)| m == mark)
        {
            self.browser.editing = None;
        }
        // Unsent screenshots are ours; sent ones are referenced by messages.
        if let Some(image) = removed.image {
            discard_screenshot(image.path, image.preview_path);
        }
        if self.browser.pins_for == Some(id) {
            self.browser.pins_for = None;
        }
        cx.notify();
    }

    pub(super) fn edit_annotation(
        &mut self,
        id: Uuid,
        mark: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(comment) = self
            .states
            .get(&id)
            .and_then(|s| s.annotations.iter().find(|a| a.mark == mark))
            .map(|a| a.comment.clone())
        else {
            return;
        };
        let editor = cx.new(Composer::new_single_line);
        editor.update(cx, |e, cx| {
            e.set_font_size(13.);
            e.set_content(comment, window, cx);
        });
        let submitted = mark.clone();
        cx.subscribe(&editor, move |this, editor, _: &composer::Submitted, cx| {
            let text = editor.read(cx).content().trim().to_owned();
            if !text.is_empty()
                && let Some(a) = this
                    .states
                    .get_mut(&id)
                    .and_then(|s| s.annotations.iter_mut().find(|a| a.mark == submitted))
            {
                a.comment = text;
            }
            this.browser.editing = None;
            this.focus_composer = true;
            cx.notify();
        })
        .detach();
        cx.subscribe(&editor, |this, _, _: &composer::Canceled, cx| {
            this.browser.editing = None;
            this.focus_composer = true;
            cx.notify();
        })
        .detach();
        editor.focus_handle(cx).focus(window, cx);
        self.browser.editing = Some((id, mark, editor));
        cx.notify();
    }

    /// Fold the chat's annotations into an outgoing draft and remember which were sent.
    pub(super) fn attach_annotations(&mut self, id: Uuid, draft: &mut Draft) {
        let Some(state) = self.states.get_mut(&id) else {
            return;
        };
        if state.annotations.is_empty() && state.panel_context.is_empty() {
            return;
        }
        let mut prompt = draft.text.clone();
        for item in &state.panel_context {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            let quote =
                super::extension::quoted_text("Text from", &item.source, "local panel", &item.text);
            prompt.push_str(quote.trim_end_matches('\n'));
        }
        let (text, images) = browser::outgoing(&prompt, &state.annotations);
        state.annotations_sent = Some((
            std::mem::replace(&mut draft.text, text),
            state
                .annotations
                .iter()
                .map(|a| a.mark.clone())
                .chain(state.panel_context.iter().map(|item| item.id.clone()))
                .collect(),
        ));
        draft.attachments.extend(images);
    }

    /// After a send was queued (or failed): drop the annotations that went out. Returns the
    /// text the user typed, for comparing with the composer.
    pub(super) fn annotations_enqueued(&mut self, id: Uuid, ok: bool) -> Option<String> {
        let state = self.states.get_mut(&id)?;
        let (typed, marks) = state.annotations_sent.take()?;
        if ok {
            state.annotations.retain(|a| !marks.contains(&a.mark));
            state.panel_context.retain(|item| !marks.contains(&item.id));
            if self.browser.list_open == Some(id) && state.annotations.is_empty() {
                self.browser.list_open = None;
            }
            if self.browser.pins_for == Some(id) {
                self.browser.pins_for = None;
            }
        }
        Some(typed)
    }

    /// Whether GPUI is drawing something the web view would cover.
    pub(super) fn browser_covered(&self, overlays: bool) -> bool {
        overlays
            || self.popup.as_ref().is_some_and(|p| !p.over_web())
            || self.settings_open
            || self.management.is_some()
    }

    /// Show or hide the web view for this frame and keep its pins in step with the chat.
    pub(super) fn sync_browser(&mut self, overlays: bool, window: &Window, cx: &mut Context<Self>) {
        // A panel closes once the chat it belongs to is off screen.
        if self.panel_chat_changed() {
            self.close_panel(window, cx, None);
            return;
        }
        // Settings acknowledgements have no Window. Close on the resulting render. A panel does
        // not depend on the setting.
        if self.browser.is_open() && !self.browser_enabled() && !self.panel_is_open() {
            self.close_browser(window, cx);
            return;
        }
        let covered = self.browser_covered(overlays);
        let focus = window.focused(cx);
        let moved = focus != self.browser.gpui_focus;
        self.browser.gpui_focus = focus;
        if let Some(host) = &self.browser.host {
            if let Err(error) = host.set_hidden(covered) {
                self.browser_surface_failed(
                    window,
                    cx,
                    format!("Could not set browser visibility: {error}"),
                );
                return;
            }
            if self.popup.is_some() || moved && self.browser.gpui_focus.is_some() {
                host.release_focus();
            }
        }
        self.sync_pins();
    }

    fn browser_surface_failed(&mut self, window: &Window, cx: &mut Context<Self>, error: String) {
        self.banner = Some(error);
        self.close_browser(window, cx);
    }

    /// A mouse-down outside the web view gives the keys back to GPUI. One over the web view
    /// is the page's own click, which GPUI sees as well; taking focus then would leave the
    /// page's comment box unable to receive typing.
    pub(super) fn browser_pointer_down(&self, position: Option<gpui::Point<gpui::Pixels>>) {
        if let Some(host) = &self.browser.host
            && !position.is_some_and(|p| host.covers(p))
        {
            host.release_focus();
        }
    }

    /// Benchmark focus check: focus the page, then click GPUI. Returns whether the page held
    /// focus before and after.
    pub(super) fn browser_focus_check(&self) -> Option<(bool, bool)> {
        let host = self.browser.host.as_ref()?;
        host.focus_page();
        let before = host.focused();
        self.browser_pointer_down(None);
        Some((before, host.focused()))
    }

    pub(super) fn benchmark_browser_divider(&self, window: &Window) -> (f32, bool) {
        let width = f32::from(window.viewport_size().width);
        let displayed = self.browser_width_limits(window).clamp(self.browser.width);
        (
            width - displayed - DIVIDER_WIDTH / 2.,
            self.browser.resize.is_some(),
        )
    }

    fn browser_width_limits(&self, window: &Window) -> WidthLimits {
        let width = f32::from(window.viewport_size().width);
        // A compact window shows the rail even while the sidebar is open over the page.
        let sidebar = if self.session.sidebar_collapsed || width < COMPACT_WINDOW_WIDTH {
            SIDEBAR_RAIL_WIDTH
        } else {
            SIDEBAR_WIDTH
        };
        // In a narrower window the Changes panel covers the page instead.
        let changes = if self.repository.open && width >= REVIEW_OVERLAY_WIDTH {
            repository::PANEL_WIDTH
        } else {
            0.
        };
        WidthLimits::new(width, sidebar + changes)
    }

    pub(super) fn render_browser(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let host = self.browser.host.clone()?;
        if self.browser.width <= 0. {
            let window_width = f32::from(window.viewport_size().width);
            self.browser.width = (window_width * 0.42).max(MIN_WIDTH);
        }
        let width = self.browser_width_limits(window).clamp(self.browser.width);
        let two_rows = width < TWO_ROW_TOOLBAR_WIDTH;
        let page = self.browser.page.clone();
        let count = self
            .active()
            .and_then(|id| self.states.get(&id))
            .map_or(0, |s| s.annotations.len());
        let panel_name = self.panel_name();
        let nav = |id: &'static str, label: &'static str, enabled: bool| {
            compact_button(id, label)
                .flex_shrink_0()
                .when(!enabled, |b| b.opacity(0.4))
        };
        let annotate = panel_name.is_none().then(|| {
            compact_button(
                "browser-annotate",
                if self.browser.annotating {
                    format!("Annotating · {count}")
                } else {
                    "Annotate".into()
                },
            )
            .flex_shrink_0()
            .when(self.browser.annotating, |b| {
                b.bg(rgb(ACCENT)).text_color(rgb(TEXT))
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.browser.annotating = !this.browser.annotating;
                let next = this.next_annotation_number();
                if let Some(host) = &this.browser.host {
                    host.set_annotating(this.browser.annotating, next);
                }
                this.browser.pins_for = None;
                cx.notify();
            }))
        });
        let (annotate, annotate_row) = if two_rows {
            (None, annotate)
        } else {
            (annotate, None)
        };
        let annotate_row = annotate_row.map(|button| {
            row()
                .h(px(34.))
                .flex_shrink_0()
                .px_2()
                .justify_end()
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(button)
        });
        let toolbar = row()
            .h(px(40.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                nav("browser-back", "‹", page.can_back).on_click(cx.listener(|this, _, _, _| {
                    if let Some(host) = &this.browser.host {
                        host.back();
                    }
                })),
            )
            .child(
                nav("browser-forward", "›", page.can_forward).on_click(cx.listener(
                    |this, _, _, _| {
                        if let Some(host) = &this.browser.host {
                            host.forward();
                        }
                    },
                )),
            )
            .child(
                nav("browser-reload", if page.loading { "×" } else { "↻" }, true).on_click(
                    cx.listener(|this, _, _, _| {
                        if let Some(host) = &this.browser.host {
                            host.reload();
                        }
                    }),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(COMPOSER))
                    .text_size(px(13.))
                    .when_some(panel_name.clone(), |d, name| d.truncate().child(name))
                    .when(panel_name.is_none(), |d| {
                        d.children(self.browser.address.clone())
                    }),
            )
            .children(annotate)
            .child(
                icon_button("browser-close", "close")
                    .aria_label(if panel_name.is_some() {
                        "Close panel"
                    } else {
                        "Close browser"
                    })
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, window, cx| this.close_browser(window, cx))),
            );
        let notice = self.browser.error.clone().map(|error| {
            row()
                .px_3()
                .py_1()
                .flex_shrink_0()
                .bg(rgb(PANEL))
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(DANGER))
                        .child(error),
                )
                .child(
                    icon_button("browser-dismiss-error", "close")
                        .size(px(20.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.browser.error = None;
                            cx.notify();
                        })),
                )
        });
        let weak = cx.entity().downgrade();
        // GPUI paints this area; the web view sits on top of it once placed.
        let placeholder = div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .bg(rgb(BACKGROUND))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(muted(if page.loading { "Loading…" } else { "" })),
            )
            .child(
                gpui::canvas(
                    move |bounds, window, _| {
                        match host.set_bounds(bounds, window.scale_factor()) {
                            Ok(false) => {}
                            Ok(true) => {
                                // It stays hidden until placed; reconcile on the next frame.
                                window.on_next_frame(move |_, cx| {
                                    let _ = weak.update(cx, |_, cx| cx.notify());
                                });
                            }
                            Err(error) => {
                                let message = match host.set_hidden(true) {
                                    Ok(()) => format!("Could not place browser: {error}"),
                                    Err(hide) => format!("Could not place browser: {error}. Could not hide it: {hide}"),
                                };
                                let failed = Rc::downgrade(&host);
                                window.on_next_frame(move |window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        if let (Some(failed), Some(current)) =
                                            (failed.upgrade(), &this.browser.host)
                                            && Rc::ptr_eq(&failed, current)
                                        {
                                            this.browser_surface_failed(window, cx, message);
                                        }
                                    });
                                });
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        // Use capture during a drag. A pointer over the embedded surface may
        // no longer hit the root div during the bubble phase.
        let owner = cx.entity().downgrade();
        let tracker = gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moving = owner.clone();
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        let _ = moving.update(cx, |this, cx| this.browser_drag(event, window, cx));
                    }
                });
                window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture
                        && event.button == gpui::MouseButton::Left
                    {
                        let _ = owner.update(cx, |this, cx| {
                            this.move_divider(f32::from(event.position.x), window, cx);
                            this.browser_drag_end(cx);
                        });
                    }
                });
            },
        )
        .absolute()
        .size(px(1.));
        let divider = div()
            .id("browser-divider")
            .w(px(DIVIDER_WIDTH))
            .aria_label(format!("Resize panel, {width:.0} pixels wide"))
            .child(tracker)
            .h_full()
            .flex_shrink_0()
            .cursor_col_resize()
            .border_l_1()
            .border_color(rgb(BORDER))
            .hover(|s| s.bg(rgb(PANEL_HOVER)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    this.browser.resize = Some(DividerDrag {
                        start_x: f32::from(event.position.x),
                        displayed_width: width,
                    });
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        Some(
            row()
                .gap_0()
                .h_full()
                .flex_shrink_0()
                .items_stretch()
                .child(divider)
                .child(
                    div()
                        .w(px(width))
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(toolbar)
                        .children(annotate_row)
                        .children(notice)
                        .child(placeholder),
                )
                .into_any_element(),
        )
    }

    /// Resize from the divider; called from the window's mouse move.
    pub(super) fn browser_drag(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.browser.resize.is_none() {
            return;
        }
        if event.pressed_button != Some(gpui::MouseButton::Left) {
            self.browser.resize = None;
            cx.notify();
            return;
        }
        self.move_divider(f32::from(event.position.x), window, cx);
    }

    fn move_divider(&mut self, x: f32, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.browser.resize else {
            return;
        };
        let width = drag.width(x, self.browser_width_limits(window));
        if self.browser.width != width {
            self.browser.width = width;
            cx.notify();
        }
    }

    pub(super) fn browser_drag_end(&mut self, cx: &mut Context<Self>) {
        if self.browser.resize.is_some() {
            self.browser.resize = None;
            cx.notify();
        }
    }

    /// The "N annotations" chip and, when expanded, the list, for a chat's composer.
    pub(super) fn render_annotations(
        &self,
        id: Uuid,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let annotations = &self.states.get(&id)?.annotations;
        if annotations.is_empty() {
            return None;
        }
        let open = self.browser.list_open == Some(id);
        let saving = annotations
            .iter()
            .any(|a| self.browser.saving.contains(&a.mark));
        let chip = compact_button(
            element_id("annotations-chip", id),
            format!(
                "{}{}",
                browser::annotation_count_label(annotations.len()),
                if saving { " · saving…" } else { "" }
            ),
        )
        .flex_shrink_0()
        .bg(rgb(PANEL_HOVER))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.browser.list_open = if this.browser.list_open == Some(id) {
                None
            } else {
                Some(id)
            };
            cx.notify();
        }));
        let mut list = div()
            .id(element_id("annotation-list", id))
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(196.))
            .overflow_y_scroll();
        if open {
            for a in annotations {
                let mark = a.mark.clone();
                let edit_mark = a.mark.clone();
                let editing = self
                    .browser
                    .editing
                    .as_ref()
                    .filter(|(chat, m, _)| *chat == id && *m == a.mark)
                    .map(|(_, _, editor)| editor.clone());
                let comment = match editing {
                    Some(editor) => div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(FOCUS))
                        .text_size(px(13.))
                        .child(editor)
                        .into_any_element(),
                    None => div()
                        .text_size(px(13.))
                        .child(a.comment.clone())
                        .into_any_element(),
                };
                list = list.child(
                    row()
                        .flex_shrink_0()
                        .items_start()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(PANEL))
                        .child(
                            div()
                                .w(px(64.))
                                .h(px(44.))
                                .flex_shrink_0()
                                .rounded_sm()
                                .bg(rgb(PANEL_HOVER))
                                .children(
                                    a.image.as_ref().and_then(|i| i.preview_path.clone()).map(
                                        |path| {
                                            thumbnail(
                                                element_id("annotation-thumb", &a.mark),
                                                path,
                                                64.,
                                                44.,
                                            )
                                        },
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().text_xs().text_color(rgb(MUTED)).truncate().child(
                                    format!("{} · {} · {}", a.number, a.label(), a.excerpt()),
                                ))
                                .child(comment),
                        )
                        .child(
                            icon_button(element_id("edit-annotation", &a.mark), "pencil")
                                .size(px(22.))
                                .flex_shrink_0()
                                .tooltip(hint("Edit comment"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_annotation(id, edit_mark.clone(), window, cx)
                                })),
                        )
                        .child(
                            icon_button(element_id("delete-annotation", &a.mark), "trash")
                                .size(px(22.))
                                .flex_shrink_0()
                                .tooltip(hint("Delete annotation"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delete_annotation(id, &mark, cx)
                                })),
                        ),
                );
            }
        }
        // Never shrinks into the editor below it; a long list scrolls inside its own box.
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_shrink_0()
                .child(row().child(chip))
                .when(open, |column| column.child(list))
                .into_any_element(),
        )
    }
}

/// What the address field shows for `url`: empty for the blank start page.
fn shown_address(url: &str) -> String {
    if url == browser::START_PAGE {
        String::new()
    } else {
        url.to_owned()
    }
}

/// Put a sent (or failed) message back in the composer for a retry: the typed text and every
/// attachment, images included, but not the browser comments block, which is kept aside in
/// `retry_comments` and added back on send.
pub(super) fn restore_sent_draft(state: &mut ChatViewState, mut draft: Draft, cx: &mut gpui::App) {
    let typed = browser::split_comments(&draft.text).0.len();
    state.retry_comments = (typed < draft.text.len()).then(|| {
        let block = draft.text.split_off(typed);
        let images = draft
            .attachments
            .iter()
            .filter(|a| a.name.starts_with("Browser comment "))
            .map(|a| a.id.clone())
            .collect();
        (block, images)
    });
    draft.selection_start = draft.selection_start.min(typed);
    draft.selection_end = draft.selection_end.min(typed);
    state.composer.update(cx, |s, cx| s.load_draft(&draft, cx));
    state.attachments = draft.attachments;
}

/// The text to send for `draft`: with a restored message's comments block put back while
/// any of its images are still attached and no new annotations were made.
pub(super) fn with_retry_comments(state: &ChatViewState, draft: &Draft) -> String {
    match &state.retry_comments {
        Some((block, images))
            if state.annotations.is_empty()
                && draft.attachments.iter().any(|a| images.contains(&a.id)) =>
        {
            format!("{}{block}", draft.text)
        }
        _ => draft.text.clone(),
    }
}
