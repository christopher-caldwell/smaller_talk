//! The only place Smaller Talk touches WebKit: one `WKWebView` mounted
//! on a GPUI composition surface.
//!
//! Nothing here exists until the pane opens. `WebHost` owns every WebKit object we retain;
//! dropping it stops loading, removes the scripts and handlers, removes the view and gives
//! keyboard focus back to GPUI. WebKit's helper processes then exit on their own.
//!
//! Memory rules this module keeps (see docs/plans/issue-29-browser.md):
//! - an identified persistent data store, never `defaultDataStore`, so WebKit's networking
//!   process exits after close. Benchmarks use a nonpersistent store;
//! - no console capture, network log, history store or favicon cache;
//! - snapshots are handed out as a retained `CGImage` to be encoded off the main thread.
//!
//! Security: the annotation script and its message handler live in a named
//! `WKContentWorld`, not the page's world. Page scripts share the DOM but cannot call the
//! script's API or post to the handler, so a page cannot forge a user comment.

use std::cell::{Cell, RefCell};

use block2::RcBlock;
use gpui::{Bounds, DevicePixels, Pixels, Window, WindowCompositionSurface, point, size};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSImage, NSView};
use objc2_foundation::{
    NSError, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest,
    NSUUID,
};
use objc2_web_kit::{
    WKContentWorld, WKNavigation, WKNavigationAction, WKNavigationDelegate, WKScriptMessage,
    WKScriptMessageHandler, WKUIDelegate, WKUserContentController, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tokio::sync::mpsc::UnboundedSender;

use super::{ANNOTATE_JS, image::Snapshot};

/// Opaque `CGImage`, so `-[NSImage CGImageForProposedRect:...]` encodes as `^{CGImage=}`.
#[repr(C)]
struct CGImageRef {
    _private: [u8; 0],
}

// SAFETY: matches the Objective-C type encoding of `CGImageRef`.
unsafe impl objc2::encode::RefEncode for CGImageRef {
    const ENCODING_REF: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGImage", &[]));
}

const HANDLER: &str = "smallerTalkAnnotation";
/// The content world the annotation script and handler share.
const WORLD: &str = "SmallerTalkAnnotate";

/// One fixed identifier, so logins persist across sessions in
/// `~/Library/WebKit/<app>/WebsiteDataStore/<uuid>`.
const STORE: &str = "6F1D2C3A-4B5E-4F60-8A7B-9C0D1E2F3A4B";

/// What the page tells the shell. Sent on the main thread.
pub(crate) enum HostEvent {
    /// The first bytes of a page arrived and it is about to show.
    Committed,
    /// The page, title or history changed; re-read `WebHost::state`.
    Navigated,
    /// A navigation finished: the annotation script must be injected again if the mode is on.
    Loaded,
    Failed(String),
    /// The JSON body the annotation script posted on save.
    Annotation(String),
    /// The snapshot taken for the annotation with this mark id.
    Snapshot(String, Result<Snapshot, String>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PageState {
    pub url: String,
    pub title: String,
    pub can_back: bool,
    pub can_forward: bool,
    pub loading: bool,
}

/// Whether this system can host the browser: identified data stores need macOS 14.
pub(crate) fn supported() -> bool {
    objc2::available!(macos = 14.0)
}

pub(crate) struct Ivars {
    events: UnboundedSender<HostEvent>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SmallerTalkBrowserDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKScriptMessageHandler for Delegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            // The handler is registered only in our world; check anyway, and accept only the
            // main frame, where the script runs.
            let ours = unsafe {
                message
                    .world()
                    .name()
                    .is_some_and(|name| name.to_string() == WORLD)
                    && message.frameInfo().isMainFrame()
            };
            if !ours {
                return;
            }
            let body = unsafe { message.body() };
            if let Ok(text) = body.downcast::<NSString>() {
                self.send(HostEvent::Annotation(text.to_string()));
            }
        }
    }

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.send(HostEvent::Navigated);
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _web: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.send(HostEvent::Committed);
            self.send(HostEvent::Navigated);
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.send(HostEvent::Navigated);
            self.send(HostEvent::Loaded);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _web: &WKWebView, _navigation: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(
            &self,
            _web: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(error);
        }
    }

    unsafe impl WKUIDelegate for Delegate {
        /// `target=_blank` and `window.open` load in the same view; there are no tabs.
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            web: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> *mut WKWebView {
            unsafe { web.loadRequest(&action.request()) };
            std::ptr::null_mut()
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, events: UnboundedSender<HostEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { events });
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, event: HostEvent) {
        let _ = self.ivars().events.send(event);
    }

    fn failed(&self, error: &NSError) {
        // -999 is a navigation cancelled by a newer one; not worth showing.
        if error.code() != -999 {
            self.send(HostEvent::Failed(error.localizedDescription().to_string()));
        }
        self.send(HostEvent::Navigated);
    }
}

/// The open browser. Dropping it releases every WebKit object we hold.
pub(crate) struct WebHost {
    host: Retained<NSView>,
    parent: Retained<NSView>,
    surface: RefCell<Option<WindowCompositionSurface>>,
    view: Retained<WKWebView>,
    delegate: Retained<Delegate>,
    world: Retained<WKContentWorld>,
    /// Whether the script carries the benchmark's mouse-less save path.
    automation: bool,
    /// The last successfully placed frame in GPUI coordinates and its backing scale.
    frame: Cell<Option<(Bounds<Pixels>, f32)>>,
    hidden: Cell<bool>,
    /// Whether any page has started to show. Until then the view would paint plain white.
    committed: Cell<bool>,
}

impl WebHost {
    /// Create the web view inside `window` and start loading `url`. `automation` is true only
    /// under the benchmark driver.
    pub fn open(
        window: &Window,
        url: &str,
        events: UnboundedSender<HostEvent>,
        automation: bool,
    ) -> Result<Self, String> {
        if !supported() {
            return Err("The browser needs macOS 14 or later.".into());
        }
        let mtm = MainThreadMarker::new().ok_or("The browser must open on the main thread")?;
        let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err("Not an AppKit window".into());
        };
        // SAFETY: GPUI's window handle points at its live content NSView.
        let host: Retained<NSView> =
            unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }
                .ok_or("No window view")?;
        let composition = window
            .enable_window_composition()
            .map_err(|e| e.to_string())?;
        let surface = composition
            .create_native_surface()
            .map_err(|e| e.to_string())?;
        let mount = || -> Result<_, String> {
            let platform = surface.platform_surface().map_err(|e| e.to_string())?;
            platform.set_visible(false).map_err(|e| e.to_string())?;
            let pointer = platform
                .platform_handle()
                .map_err(|e| e.to_string())?
                .downcast::<usize>()
                .map_err(|_| "Native surface did not return an AppKit view")?;
            // SAFETY: GPUI Fast 0.1.10 returns the live AppKit container as a usize.
            let parent = unsafe { Retained::retain(*pointer as *mut NSView) }
                .ok_or("Native surface has no view")?;
            if unsafe { parent.superview() }.is_none() {
                return Err("Native surface is not attached".into());
            }
            let delegate = Delegate::new(mtm, events);
            let world = unsafe { WKContentWorld::worldWithName(&NSString::from_str(WORLD), mtm) };
            let view = autoreleasepool(|_| unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                if automation {
                    config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
                } else {
                    let id = NSUUID::initWithUUIDString(
                        <NSUUID as objc2::AllocAnyThread>::alloc(),
                        &NSString::from_str(STORE),
                    )
                    .ok_or("Invalid data store id")?;
                    config
                        .setWebsiteDataStore(&WKWebsiteDataStore::dataStoreForIdentifier(&id, mtm));
                }
                // Reachable only from scripts we evaluate in `world`, never from the page.
                config
                    .userContentController()
                    .addScriptMessageHandler_contentWorld_name(
                        ProtocolObject::from_ref(&*delegate),
                        &world,
                        &NSString::from_str(HANDLER),
                    );
                let view = WKWebView::initWithFrame_configuration(
                    WKWebView::alloc(mtm),
                    NSRect::new(NSPoint::new(0., 0.), NSSize::new(1., 1.)),
                    &config,
                );
                view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                view.setAllowsBackForwardNavigationGestures(true);
                parent.addSubview(&view);
                Ok::<_, String>(view)
            })?;
            Ok((parent, view, delegate, world))
        };
        let (parent, view, delegate, world) = match mount() {
            Ok(mounted) => mounted,
            Err(error) => {
                composition
                    .remove_surface(surface.id())
                    .map_err(|cleanup| {
                        format!("{error}; native surface cleanup failed: {cleanup}")
                    })?;
                return Err(error);
            }
        };
        let this = Self {
            host,
            parent,
            surface: RefCell::new(Some(surface)),
            view,
            delegate,
            world,
            automation,
            frame: Cell::new(None),
            hidden: Cell::new(true),
            committed: Cell::new(false),
        };
        this.load(url);
        Ok(this)
    }

    pub fn load(&self, url: &str) {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            self.delegate
                .send(HostEvent::Failed(format!("Not a valid address: {url}")));
            return;
        };
        unsafe { self.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
    }

    pub fn back(&self) {
        unsafe { self.view.goBack() };
    }

    pub fn forward(&self) {
        unsafe { self.view.goForward() };
    }

    pub fn reload(&self) {
        unsafe {
            if self.view.isLoading() {
                self.view.stopLoading();
            } else {
                self.view.reload();
            }
        }
    }

    pub fn state(&self) -> PageState {
        unsafe {
            PageState {
                url: self
                    .view
                    .URL()
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                title: self.view.title().map(|s| s.to_string()).unwrap_or_default(),
                can_back: self.view.canGoBack(),
                can_forward: self.view.canGoForward(),
                loading: self.view.isLoading(),
            }
        }
    }

    /// Place the native surface in device pixels and its child in local AppKit points.
    /// Returns true on initial placement so the shell can reconcile visibility.
    pub fn set_bounds(&self, bounds: Bounds<Pixels>, scale: f32) -> anyhow::Result<bool> {
        let surface = self.surface.borrow();
        let Some(surface) = surface.as_ref() else {
            return Ok(false);
        };
        let previous = self.frame.get();
        if previous == Some((bounds, scale)) {
            return Ok(false);
        }
        surface
            .platform_surface()?
            .set_bounds(device_bounds(bounds, scale))?;
        self.view.setFrame(self.parent.bounds());
        self.frame.set(Some((bounds, scale)));
        Ok(previous.is_none())
    }

    /// The last rendered canvas may still own this host. Detach before it is dropped.
    pub fn detach(&self, window: &Window) -> anyhow::Result<()> {
        let Some(surface) = self.surface.borrow_mut().take() else {
            return Ok(());
        };
        self.release_focus();
        self.hidden.set(true);
        self.view.removeFromSuperview();
        let result = window
            .enable_window_composition()
            .and_then(|composition| composition.remove_surface(surface.id()));
        if result.is_err() {
            // If composition rolls back removal, keep the empty container from taking input.
            self.parent.setHidden(true);
            self.parent.removeFromSuperview();
        }
        result
    }

    /// Whether a point in GPUI window coordinates is over the visible web view. GPUI also
    /// sees mouse events that AppKit delivers to the web view.
    pub fn covers(&self, point: gpui::Point<Pixels>) -> bool {
        !self.hidden.get()
            && self
                .frame
                .get()
                .is_some_and(|(bounds, _)| bounds.contains(&point))
    }

    /// The first page has started to show, so the view may appear.
    pub fn mark_committed(&self) {
        self.committed.set(true);
    }

    /// Hide the whole native surface for unsupported overlays so AppKit routes hits to GPUI.
    pub fn set_hidden(&self, covered: bool) -> anyhow::Result<()> {
        let hidden = covered || self.frame.get().is_none() || !self.committed.get();
        if self.hidden.get() == hidden {
            return Ok(());
        }
        let surface = self.surface.borrow();
        let Some(surface) = surface.as_ref() else {
            return Ok(());
        };
        if hidden {
            self.release_focus();
        }
        if let Err(error) = surface
            .platform_surface()
            .and_then(|s| s.set_visible(!hidden))
        {
            self.release_focus();
            self.parent.setHidden(true);
            self.hidden.set(true);
            return Err(error);
        }
        self.hidden.set(hidden);
        Ok(())
    }

    /// Whether the page currently holds keyboard focus.
    pub fn focused(&self) -> bool {
        self.host
            .window()
            .and_then(|w| w.firstResponder())
            .and_then(|r| r.downcast::<NSView>().ok())
            .is_some_and(|v| v.isDescendantOf(&self.view))
    }

    /// Give keyboard focus back to GPUI's view if the page holds it. AppKit does not move
    /// first responder when GPUI's own view is clicked, so the shell calls this on every
    /// GPUI mouse-down and focus change; otherwise typing keeps going to the page.
    pub fn release_focus(&self) {
        if self.focused()
            && let Some(window) = self.host.window()
        {
            window.makeFirstResponder(Some(&self.host));
        }
    }

    /// Give the page keyboard focus (benchmark focus check).
    pub fn focus_page(&self) {
        if let Some(window) = self.host.window() {
            window.makeFirstResponder(Some(&self.view));
        }
    }

    /// Turn annotation mode on or off; `next` is the number the next saved comment gets.
    pub fn set_annotating(&self, enable: bool, next: usize) {
        self.evaluate(format!(
            "{ANNOTATE_JS}({enable}, {next}, {})",
            self.automation
        ));
    }

    /// Keep only the listed page marks, with their fixed numbers: `(mark id, number)`.
    pub fn sync_marks(&self, keep: &[(&str, usize)], next: usize) {
        let keep = serde_json::to_string(keep).unwrap_or_else(|_| "[]".into());
        self.evaluate(format!(
            "window.__smallerTalkAnnotate && window.__smallerTalkAnnotate.sync({keep}, {next})"
        ));
    }

    /// Save one annotation through the script's normal save path, without the mouse. Only
    /// exists in the script when the host was opened for the benchmark driver.
    pub fn automate(&self, area: bool, rect: [f64; 4], comment: &str) {
        if !self.automation {
            return;
        }
        let comment = serde_json::to_string(comment).unwrap_or_else(|_| "\"\"".into());
        let [x, y, w, h] = rect;
        self.evaluate(format!(
            "window.__smallerTalkAnnotate && window.__smallerTalkAnnotate.automate && window.__smallerTalkAnnotate.automate({area}, {x}, {y}, {w}, {h}, {comment})"
        ));
    }

    /// Run `source` in the main frame, in our content world only.
    fn evaluate(&self, source: String) {
        unsafe {
            self.view
                .evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(&source),
                    None,
                    &self.world,
                    None,
                )
        };
    }

    /// Snapshot the visible page, overlay included, and report it as
    /// `HostEvent::Snapshot(mark, ..)`: a retained `CGImage` to encode off the main thread.
    pub fn snapshot(&self, mark: String) {
        let events = self.delegate.ivars().events.clone();
        let done = Cell::new(Some(move |result| {
            let _ = events.send(HostEvent::Snapshot(mark, result));
        }));
        let block = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
            let Some(done) = done.take() else {
                return;
            };
            if let Some(error) = unsafe { error.as_ref() } {
                done(Err(error.localizedDescription().to_string()));
                return;
            }
            let Some(image) = (unsafe { image.as_ref() }) else {
                done(Err("WebKit returned no snapshot".into()));
                return;
            };
            let result = autoreleasepool(|_| unsafe {
                let cg: *const CGImageRef = msg_send![
                    image,
                    CGImageForProposedRect: std::ptr::null_mut::<NSRect>(),
                    context: std::ptr::null_mut::<AnyObject>(),
                    hints: std::ptr::null_mut::<AnyObject>()
                ];
                Snapshot::retain(cg.cast()).ok_or_else(|| "The snapshot has no image".to_owned())
            });
            done(result);
        });
        unsafe {
            self.view
                .takeSnapshotWithConfiguration_completionHandler(None, &block)
        };
    }
}

impl Drop for WebHost {
    fn drop(&mut self) {
        autoreleasepool(|_| unsafe {
            self.view.stopLoading();
            self.view.setNavigationDelegate(None);
            self.view.setUIDelegate(None);
            let controller = self.view.configuration().userContentController();
            controller.removeAllUserScripts();
            controller.removeScriptMessageHandlerForName_contentWorld(
                &NSString::from_str(HANDLER),
                &self.world,
            );
            if self.surface.get_mut().is_some() {
                self.release_focus();
                self.parent.setHidden(true);
                self.view.removeFromSuperview();
                self.parent.removeFromSuperview();
            }
        });
    }
}

/// Round the edges together so neighboring panes agree on their device-pixel boundary.
fn device_bounds(bounds: Bounds<Pixels>, scale: f32) -> Bounds<DevicePixels> {
    let device = |p: Pixels| DevicePixels((f32::from(p) * scale).round() as i32);
    let left = device(bounds.left());
    let top = device(bounds.top());
    let right = device(bounds.right());
    let bottom = device(bounds.bottom());
    Bounds {
        origin: point(left, top),
        size: size(
            DevicePixels((right.0 - left.0).max(0)),
            DevicePixels((bottom.0 - top.0).max(0)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn native_frame_rounds_each_edge_at_the_current_scale() {
        let bounds = Bounds {
            origin: point(px(0.4), px(2.3)),
            size: size(px(1.3), px(4.0)),
        };
        assert_eq!(
            device_bounds(bounds, 2.0),
            Bounds {
                origin: point(DevicePixels(1), DevicePixels(5)),
                size: size(DevicePixels(2), DevicePixels(8)),
            }
        );
        assert_eq!(
            device_bounds(bounds, 1.0),
            Bounds {
                origin: point(DevicePixels(0), DevicePixels(2)),
                size: size(DevicePixels(2), DevicePixels(4)),
            }
        );
    }
}
