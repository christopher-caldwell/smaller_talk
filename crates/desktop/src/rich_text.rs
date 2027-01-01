use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use gpui::{
    App, ClipboardItem, Context, FocusHandle, Focusable, HighlightStyle, IntoElement, KeyBinding,
    MouseButton, PromptButton, PromptLevel, Render, StyledText, WeakEntity, Window, actions,
    canvas, div, prelude::*, px, rgba,
};
use smaller_talk_application::effective_workspace;
use unicode_segmentation::UnicodeSegmentation;
use url::Url;
use uuid::Uuid;

use crate::{
    selection::{self, MessageSelection, SelectionPoint, SharedSelection},
    shell::ChatsView,
};

actions!(rich_text, [Copy, SelectAll]);

#[derive(Default)]
struct TextSelection {
    anchor: usize,
    caret: usize,
    dragging: bool,
}

impl TextSelection {
    fn clear(&mut self) {
        self.anchor = 0;
        self.caret = 0;
        self.dragging = false;
    }

    fn select_all(&mut self, text_len: usize) {
        self.anchor = 0;
        self.caret = text_len;
        self.dragging = false;
    }

    fn has_selection(&self) -> bool {
        self.anchor != self.caret || self.dragging
    }

    fn range(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
}

/// A transcript block whose selection is shared with the other blocks of its message.
#[derive(Clone)]
pub struct SharedBlock {
    pub group: SharedSelection,
    pub message: Uuid,
    pub block: usize,
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, Some("ResponseText")),
        KeyBinding::new("cmd-a", SelectAll, Some("ResponseText")),
    ]);
}

pub struct RichText {
    pub text: String,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
    pub links: Vec<(Range<usize>, String)>,
    focus: FocusHandle,
    selection: TextSelection,
    selection_owner: Option<(WeakEntity<ChatsView>, Uuid, Uuid, String)>,
    /// Set for transcript blocks; standalone text keeps its own `selection`.
    shared: Option<SharedBlock>,
    /// The left button went down in this text and has not been released.
    pressed: bool,
}

impl RichText {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            text: String::new(),
            highlights: vec![],
            links: vec![],
            focus: cx.focus_handle(),
            selection: TextSelection::default(),
            selection_owner: None,
            shared: None,
            pressed: false,
        }
    }
    pub fn share_selection(&mut self, shared: Option<SharedBlock>) {
        self.shared = shared;
    }
    pub fn coordinate_selection(
        &mut self,
        owner: WeakEntity<ChatsView>,
        chat: Uuid,
        message: Uuid,
        key: String,
    ) {
        self.selection_owner = Some((owner, chat, message, key));
    }
    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }
    fn coordinate_with_siblings(&self, cx: &mut Context<Self>) {
        let Some((owner, chat, active_message, active_key)) = self.selection_owner.clone() else {
            return;
        };
        let standalone = self.shared.is_none();
        let _ = owner.update(cx, |view, cx| {
            if let Some(state) = view.states.get(&chat) {
                if standalone {
                    state.selection.borrow_mut().clear();
                }
                for ((message, key), entity) in &state.rich {
                    if *message != active_message || key != &active_key {
                        entity.update(cx, |text, cx| {
                            if text.has_selection() {
                                text.clear_selection();
                                cx.notify();
                            }
                        });
                    }
                }
            }
        });
    }
    pub fn set(
        &mut self,
        text: String,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        links: Vec<(Range<usize>, String)>,
    ) {
        self.text = text;
        self.highlights = highlights;
        self.links = links;
        self.selection.anchor = selection::boundary(&self.text, self.selection.anchor);
        self.selection.caret = selection::boundary(&self.text, self.selection.caret);
    }
    fn show_file_link(&self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self
            .selection_owner
            .as_ref()
            .and_then(|(owner, chat, _, _)| {
                let owner = owner.upgrade()?;
                let view = owner.read(cx);
                let state = view.states.get(chat)?;
                effective_workspace(
                    &view.services.launch_folder,
                    &state.preferences,
                    &view.projects,
                )
                .ok()
            });
        let Some(path) = file_link_path(target, workspace.as_deref()) else {
            return;
        };
        let display = path.display().to_string();
        let action = window.prompt(
            PromptLevel::Info,
            "File link",
            Some(&display),
            &[
                PromptButton::ok("Copy Path"),
                PromptButton::ok("Open File"),
                #[cfg(target_os = "macos")]
                PromptButton::ok("Quick Look"),
                PromptButton::cancel("Close"),
            ],
            cx,
        );
        cx.spawn(async move |_, cx| {
            if let Ok(action) = action.await {
                cx.update(|cx| match action {
                    0 => cx.write_to_clipboard(ClipboardItem::new_string(display)),
                    1 => {
                        if let Ok(url) = Url::from_file_path(path) {
                            cx.open_url(url.as_str());
                        }
                    }
                    #[cfg(target_os = "macos")]
                    2 => {
                        std::thread::spawn(move || {
                            let _ = std::process::Command::new("/usr/bin/qlmanage")
                                .arg("-p")
                                .arg(path)
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status();
                        });
                    }
                    _ => {}
                });
            }
        })
        .detach();
    }

    pub fn has_selection(&self) -> bool {
        self.selection.has_selection()
    }

    fn selected_range(&self) -> Range<usize> {
        match &self.shared {
            Some(shared) => shared
                .group
                .borrow()
                .selection
                .and_then(|s| s.range_in(shared.message, shared.block, &self.text))
                .unwrap_or_default(),
            None => self.selection.range(),
        }
    }

    /// Whether the press that is ending started here without selecting any text.
    fn released_as_click(&self) -> bool {
        match &self.shared {
            Some(shared) => {
                self.pressed
                    && shared.group.borrow().selection.is_some_and(|s| {
                        s.message == shared.message
                            && s.anchor.block == shared.block
                            && s.is_collapsed()
                    })
            }
            None => self.selection.dragging && self.selection.range().is_empty(),
        }
    }

    fn release(&mut self) {
        self.pressed = false;
        self.selection.dragging = false;
        if let Some(shared) = &self.shared {
            shared.group.borrow_mut().end_drag();
        }
    }

    /// Run a transcript-wide selection command on the owning chat view.
    fn with_owner(
        &self,
        cx: &mut Context<Self>,
        command: impl FnOnce(&mut ChatsView, Uuid, Uuid, &mut Context<ChatsView>),
    ) {
        if let (Some(shared), Some((owner, chat, _, _))) = (&self.shared, &self.selection_owner) {
            let (message, chat) = (shared.message, *chat);
            let _ = owner.update(cx, |view, cx| command(view, chat, message, cx));
        }
    }
}

impl Focusable for RichText {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for RichText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected_range();
        let default = window.text_style();
        let mut runs = Vec::with_capacity(self.highlights.len() + 1);
        let mut start = 0;
        // Markdown, syntax and diff spans arrive in order without overlap. Only the
        // selection can split a span or the plain text between spans.
        let mut append = |end: usize, style: &gpui::TextStyle| {
            for stop in [selected.start.min(end), selected.end.min(end), end] {
                if stop > start {
                    let mut run = style.to_run(stop - start);
                    if selected.contains(&start) {
                        run.background_color = Some(rgba(0x8198b866).into());
                    }
                    runs.push(run);
                    start = stop;
                }
            }
        };
        for (range, mark) in &self.highlights {
            append(range.start, &default);
            append(range.end, &default.clone().highlight(*mark));
        }
        append(self.text.len(), &default);
        let styled = StyledText::new(&self.text).with_runs(runs);
        let down_layout = styled.layout().clone();
        let move_layout = down_layout.clone();
        let up_layout = down_layout.clone();
        // Register this block's layout in paint, after prepaint has placed it, so a drag that
        // leaves the block can still be resolved against it.
        let register = self.shared.clone().map(|shared| {
            let layout = down_layout.clone();
            canvas(
                |_, _, _| {},
                move |_, _, _, _| {
                    shared
                        .group
                        .borrow_mut()
                        .register(shared.message, shared.block, layout)
                },
            )
            .absolute()
            .size_0()
        });
        div()
            .id("selectable-response")
            .key_context("ResponseText")
            .track_focus(&self.focus)
            .cursor_text()
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                if this.shared.is_some() {
                    this.with_owner(cx, |view, chat, _, cx| {
                        view.copy_transcript_selection(chat, cx)
                    });
                    return;
                }
                let range = this.selection.range();
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(this.text[range].to_owned()));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.coordinate_with_siblings(cx);
                if this.shared.is_some() {
                    this.with_owner(cx, |view, chat, message, cx| {
                        view.select_transcript_message(chat, message, cx)
                    });
                } else {
                    this.selection.select_all(this.text.len());
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.coordinate_with_siblings(cx);
                    this.focus.focus(window, cx);
                    this.pressed = true;
                    let byte = selection::boundary(
                        &this.text,
                        selection::index_in_layout(&down_layout, event.position),
                    );
                    let word = (event.click_count >= 2)
                        .then(|| {
                            this.text
                                .unicode_word_indices()
                                .find(|(i, word)| *i <= byte && byte <= *i + word.len())
                        })
                        .flatten()
                        .map(|(offset, word)| {
                            (
                                selection::boundary(&this.text, offset),
                                selection::boundary(&this.text, offset + word.len()),
                            )
                        });
                    if let Some(shared) = &this.shared {
                        let at = SelectionPoint {
                            block: shared.block,
                            byte,
                        };
                        let mut selected = MessageSelection::collapsed(shared.message, at);
                        if let Some((start, end)) = word {
                            selected.anchor.byte = start;
                            selected.head.byte = end;
                            selected.dragging = false;
                        }
                        shared.group.borrow_mut().selection = Some(selected);
                    } else {
                        this.selection.anchor = byte;
                        this.selection.caret = byte;
                        this.selection.dragging = true;
                        if let Some((start, end)) = word {
                            this.selection.anchor = start;
                            this.selection.caret = end;
                            this.selection.dragging = false;
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    // Transcript blocks are dragged by the transcript's window-level listener.
                    if this.shared.is_none() && this.selection.dragging {
                        this.selection.caret = selection::boundary(
                            &this.text,
                            selection::index_in_layout(&move_layout, event.position),
                        );
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseUpEvent, window, cx| {
                    if this.released_as_click()
                        && let Ok(byte) = up_layout.index_for_position(event.position)
                        && let Some((_, target)) =
                            this.links.iter().find(|(r, _)| r.contains(&byte))
                    {
                        if let Some(details) = smaller_talk_application::annotation_details(target)
                        {
                            let _closed = window.prompt(
                                PromptLevel::Info,
                                "Annotation details",
                                Some(&details),
                                &[PromptButton::ok("Close")],
                                cx,
                            );
                        } else if target.starts_with("https://")
                            || target.starts_with("http://")
                            || target.starts_with("mailto:")
                        {
                            cx.open_url(target);
                        } else {
                            this.show_file_link(target, window, cx);
                        }
                    }
                    this.release();
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.release();
                    cx.notify();
                }),
            )
            .w_full()
            .min_w(px(0.))
            .child(styled)
            .children(register)
    }
}

fn file_link_path(target: &str, workspace: Option<&Path>) -> Option<PathBuf> {
    if target.is_empty() || target.starts_with(['#', '?']) || target.starts_with("//") {
        return None;
    }
    if let Ok(url) = Url::parse(target) {
        return url.to_file_path().ok();
    }
    let base = if target.starts_with('/') {
        Url::from_directory_path("/").ok()?
    } else {
        Url::from_directory_path(workspace?).ok()?
    };
    base.join(target).ok()?.to_file_path().ok()
}

#[cfg(test)]
mod tests {
    use super::{TextSelection, file_link_path};
    use std::path::Path;

    #[test]
    fn local_links_resolve_to_paths_without_treating_web_links_as_files() {
        let workspace = Some(Path::new("/workspace/project"));
        for (destination, expected) in [
            ("/tmp/a%20file.rs", "/tmp/a file.rs"),
            ("file:///tmp/a%20file.rs", "/tmp/a file.rs"),
            ("src/lib.rs#L12", "/workspace/project/src/lib.rs"),
        ] {
            assert_eq!(
                file_link_path(destination, workspace).as_deref(),
                Some(Path::new(expected))
            );
        }
        for destination in [
            "#section",
            "https://example.com",
            "//example.com",
            "file://example.com/a",
        ] {
            assert_eq!(file_link_path(destination, workspace), None);
        }
    }

    #[test]
    fn clearing_selection_removes_copy_and_rewrite_selection_state() {
        let mut selection = TextSelection {
            anchor: 2,
            caret: 7,
            dragging: true,
        };
        assert!(selection.has_selection());
        assert_eq!(selection.range(), 2..7);

        selection.clear();

        assert!(!selection.has_selection());
        assert!(selection.range().is_empty());
        assert!(!selection.dragging);
    }

    #[test]
    fn select_all_replaces_prior_range_and_stops_dragging() {
        let mut selection = TextSelection {
            anchor: 5,
            caret: 8,
            dragging: true,
        };

        selection.select_all(12);

        assert_eq!(selection.range(), 0..12);
        assert!(selection.has_selection());
        assert!(!selection.dragging);
    }
}
