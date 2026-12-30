use gpui::{
    AnyElement, ElementId, IntoElement, ParentElement, Stateful, Styled, div, prelude::*, px, rgb,
};

pub const BACKGROUND: u32 = 0x191c1f;
pub const PANEL: u32 = 0x242629;
pub const PANEL_HOVER: u32 = 0x36363d;
pub const NAVIGATION: u32 = 0x201a36;
pub const NAV_HOVER: u32 = 0x34294d;
pub const NAV_SELECTED: u32 = 0x73cc8f;
pub const SELECTED_INK: u32 = 0x14251b;
pub const CHROME: u32 = 0x302360;
pub const COMPOSER: u32 = 0x303134;
pub const MENU: u32 = 0x242427;
pub const ACCENT: u32 = 0x92cda4;
pub const ATTENTION: u32 = 0xe5c07b;
pub const FOCUS: u32 = 0xa6a6ad;
pub const TEXT: u32 = 0xf1f0f4;
pub const MUTED: u32 = 0xb4afbe;
pub const DANGER: u32 = 0xf39caa;
pub const BORDER: u32 = 0x414047;
pub const SEND: u32 = 0xf4f3f7;
pub const SIDEBAR_WIDTH: f32 = 248.;
pub const SIDEBAR_RAIL_WIDTH: f32 = 48.;
/// Narrower windows keep the sidebar as a rail and open it over the content.
pub const COMPACT_WINDOW_WIDTH: f32 = 720.;
/// Narrower windows open the Changes panel over the content instead of beside it.
pub const REVIEW_OVERLAY_WIDTH: f32 = 1100.;

pub fn compact_button(id: impl Into<ElementId>, label: impl Into<String>) -> Stateful<gpui::Div> {
    compact_button_with_hover(id, label, PANEL_HOVER)
}

pub fn compact_button_with_hover(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    hover: u32,
) -> Stateful<gpui::Div> {
    button_with_hover(id, label, hover)
        .px_2()
        .py_1()
        .text_size(px(13.))
}

pub fn icon_button(id: impl Into<ElementId>, name: &'static str) -> Stateful<gpui::Div> {
    icon_button_with_hover(id, name, PANEL_HOVER)
}

pub fn icon_button_with_hover(
    id: impl Into<ElementId>,
    name: &'static str,
    hover: u32,
) -> Stateful<gpui::Div> {
    compact_button_with_hover(id, "", hover)
        .size(px(28.))
        .flex_shrink_0()
        .px_0()
        .py_0()
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name).size(px(15.)).text_color(rgb(MUTED)))
}

pub fn quiet_border() -> gpui::Rgba {
    gpui::rgba((BORDER << 8) | 0x66)
}

pub fn button(id: impl Into<ElementId>, label: impl Into<String>) -> Stateful<gpui::Div> {
    button_with_hover(id, label, PANEL_HOVER)
}
pub fn button_with_hover(
    id: impl Into<ElementId>,
    label: impl Into<String>,
    hover: u32,
) -> Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .role(gpui::Role::Button)
        .when(!label.is_empty(), |button| button.aria_label(label.clone()))
        .tab_index(0)
        .border_1()
        .border_color(gpui::rgba(0))
        .focus(|s| s.border_color(rgb(FOCUS)).bg(rgb(PANEL_HOVER)))
        .px_3()
        .py_2()
        .rounded_md()
        .text_sm()
        .text_color(rgb(TEXT))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(hover)))
        .when(!label.is_empty(), |button| button.child(label))
}
pub fn muted(text: impl Into<String>) -> AnyElement {
    div()
        .text_sm()
        .text_color(rgb(MUTED))
        .child(text.into())
        .into_any_element()
}
pub fn row() -> gpui::Div {
    div().flex().items_center().gap_2().min_w(px(0.))
}

pub fn thumbnail(
    id: impl Into<ElementId>,
    path: std::path::PathBuf,
    width: f32,
    height: f32,
) -> AnyElement {
    // A fixed, clipped box: whatever the image's aspect ratio, it never grows past or
    // paints outside its tile, and a flex parent cannot shrink it.
    div()
        .w(px(width))
        .h(px(height))
        .flex_shrink_0()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .child(
            // Scope decoded textures to this mounted thumbnail instead of the global asset cache.
            gpui::image_cache(gpui::retain_all(id)).child(
                gpui::img(path)
                    .max_w(px(width))
                    .max_h(px(height))
                    .w(px(width))
                    .h(px(height))
                    // Without this the image's own ratio replaces the height.
                    .aspect_ratio(width / height)
                    .object_fit(gpui::ObjectFit::Contain),
            ),
        )
        .into_any_element()
}

struct Hint {
    text: String,
    visible: bool,
    _delay: gpui::Task<()>,
}
impl Hint {
    fn new(text: String, cx: &mut gpui::Context<Self>) -> Self {
        // GPUI waits 500 ms before building a tooltip. Keep it empty for
        // another second; dropping the tooltip cancels this view-owned task.
        let delay = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1000))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.visible = true;
                cx.notify();
            });
        });
        Self {
            text,
            visible: false,
            _delay: delay,
        }
    }
}
impl gpui::Render for Hint {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div().when(self.visible, |view| {
            view.max_w(px(300.))
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(PANEL))
                .text_color(rgb(TEXT))
                .text_sm()
                .shadow_lg()
                .child(self.text.clone())
        })
    }
}

pub fn hint(
    text: impl Into<String>,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView {
    let text = text.into();
    move |_, cx| {
        use gpui::AppContext as _;
        cx.new(|cx| Hint::new(text.clone(), cx)).into()
    }
}

// Keep vertical gestures in the transcript; wide blocks own only their horizontal axis.
pub fn horizontal_scroller(
    id: impl Into<ElementId>,
    scroll: &gpui::ScrollHandle,
) -> Stateful<gpui::Div> {
    let handle = scroll.clone();
    let mut view = div()
        .id(id)
        .tab_index(0)
        .w_full()
        .min_w(px(0.))
        .overflow_x_scroll()
        .track_scroll(scroll)
        .focus(|s| s.bg(rgb(PANEL_HOVER)))
        .tooltip(hint("Scroll horizontally; use Left/Right when focused"))
        .on_key_down(move |event, window, cx| {
            let mut offset = handle.offset();
            match event.keystroke.key.as_str() {
                "left" => offset.x += px(40.),
                "right" => offset.x -= px(40.),
                "home" => offset.x = px(0.),
                "end" => offset.x = -handle.max_offset().x,
                _ => return,
            }
            handle.set_offset(offset);
            window.prevent_default();
            cx.stop_propagation();
            window.refresh();
        });
    view.style().restrict_scroll_to_axis = Some(true);
    view
}

pub struct Icons;
impl gpui::AssetSource for Icons {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "ellipsis" => include_bytes!("../assets/icons/ellipsis.svg"),
            "sort" => include_bytes!("../assets/icons/sort.svg"),
            "filter" => include_bytes!("../assets/icons/filter.svg"),
            "archive" => include_bytes!("../assets/icons/archive.svg"),
            "pencil" => include_bytes!("../assets/icons/pencil.svg"),
            "folder" => include_bytes!("../assets/icons/folder.svg"),
            "link" => include_bytes!("../assets/icons/link.svg"),
            "clock" => include_bytes!("../assets/icons/clock.svg"),
            "trash" => include_bytes!("../assets/icons/trash.svg"),
            "chevron" => include_bytes!("../assets/icons/chevron.svg"),
            "compose" => include_bytes!("../assets/icons/compose.svg"),
            "queue" => include_bytes!("../assets/icons/queue.svg"),
            "copy" => include_bytes!("../assets/icons/copy.svg"),
            "speaker" => include_bytes!("../assets/icons/speaker.svg"),
            "logs" => include_bytes!("../assets/icons/logs.svg"),
            "search" => include_bytes!("../assets/icons/search.svg"),
            "sidebar" => include_bytes!("../assets/icons/sidebar.svg"),
            "settings" => include_bytes!("../assets/icons/settings.svg"),
            "plus" => include_bytes!("../assets/icons/plus.svg"),
            "close" => include_bytes!("../assets/icons/close.svg"),
            "chevron-down" => include_bytes!("../assets/icons/chevron-down.svg"),
            "arrow-up" => include_bytes!("../assets/icons/arrow-up.svg"),
            "panes" => include_bytes!("../assets/icons/panes.svg"),
            "cube" => include_bytes!("../assets/icons/cube.svg"),
            "split-right" => include_bytes!("../assets/icons/split-right.svg"),
            "split-down" => include_bytes!("../assets/icons/split-down.svg"),
            "play" => include_bytes!("../assets/icons/play.svg"),
            "stop" => include_bytes!("../assets/icons/stop.svg"),
            "task-pending" => include_bytes!("../assets/icons/task-pending.svg"),
            "task-active" => include_bytes!("../assets/icons/task-active.svg"),
            "task-done" => include_bytes!("../assets/icons/task-done.svg"),
            _ => return Ok(None),
        };
        Ok(Some(std::borrow::Cow::Borrowed(bytes)))
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<gpui::SharedString>> {
        Ok(Vec::new())
    }
}
pub fn icon(name: &'static str) -> gpui::Svg {
    gpui::svg()
        .path(name)
        .size(px(16.))
        .flex_shrink_0()
        .text_color(rgb(TEXT))
}
pub fn menu_item(id: impl Into<ElementId>, name: &'static str, label: &str) -> Stateful<gpui::Div> {
    button(id, "")
        .aria_label(label.to_owned())
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .py_1()
        .px_2()
        .child(icon(name))
        .child(label.to_owned())
}
