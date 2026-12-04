//! The only place Smaller Talk touches WebKit: one `WKWebView` added as a subview of GPUI's
//! own `NSView`.
//!
//! Nothing here exists until the pane opens. `WebHost` owns every WebKit object we retain;
//! dropping it stops loading, removes the scripts and handlers, removes the view and gives
//! keyboard focus back to GPUI. WebKit's helper processes then exit on their own.
//!
//! Memory rules this module keeps (see docs/plans/issue-29-browser.md):
//! - an identified persistent data store, never `defaultDataStore`, so WebKit's networking
//!   process exits after close;
//! - no console capture, network log, history store or favicon cache;
//! - snapshots are handed out as a retained `CGImage` to be encoded off the main thread.
//!
//! Security: the annotation script and its message handler live in a named
//! `WKContentWorld`, not the page's world. Page scripts share the DOM but cannot call the
//! script's API or post to the handler, so a page cannot forge a user comment.

use std::cell::Cell;

use block2::RcBlock;
use gpui::{Bounds, Pixels, Window};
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
    view: Retained<WKWebView>,
    delegate: Retained<Delegate>,
    world: Retained<WKContentWorld>,
    /// Whether the script carries the benchmark's mouse-less save path.
    automation: bool,
    frame: Cell<Option<[f64; 4]>>,
    /// Where the web view sits in GPUI window coordinates.
    bounds: Cell<Option<Bounds<Pixels>>>,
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
        let delegate = Delegate::new(mtm, events);
        let world = unsafe { WKContentWorld::worldWithName(&NSString::from_str(WORLD), mtm) };
        let view = autoreleasepool(|_| unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            let id = NSUUID::initWithUUIDString(
                <NSUUID as objc2::AllocAnyThread>::alloc(),
                &NSString::from_str(STORE),
            )
            .ok_or("Invalid data store id")?;
            config.setWebsiteDataStore(&WKWebsiteDataStore::dataStoreForIdentifier(&id, mtm));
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
            // Hidden until the pane reports where it is.
            view.setHidden(true);
            host.addSubview(&view);
            Ok::<_, String>(view)
        })?;
        let this = Self {
            host,
            view,
            delegate,
            world,
            automation,
            frame: Cell::new(None),
            bounds: Cell::new(None),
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

    /// Place the web view over `bounds`, given in GPUI window coordinates (logical pixels,
    /// origin top left). AppKit frames are in points too; only the origin depends on whether
    /// GPUI's view is flipped.
    pub fn set_bounds(&self, bounds: Bounds<Pixels>) {
        self.bounds.set(Some(bounds));
        let (x, top, width, height) = (
            f64::from(f32::from(bounds.origin.x)),
            f64::from(f32::from(bounds.origin.y)),
            f64::from(f32::from(bounds.size.width)).max(0.),
            f64::from(f32::from(bounds.size.height)).max(0.),
        );
        let y = if self.host.isFlipped() {
            top
        } else {
            self.host.bounds().size.height - top - height
        };
        let key = [x, y, width, height];
        if self.frame.get() == Some(key) {
            return;
        }
        self.frame.set(Some(key));
        self.view
            .setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)));
    }

    /// Whether a point in GPUI window coordinates is over the visible web view. GPUI also
    /// sees mouse events that AppKit delivers to the web view.
    pub fn covers(&self, point: gpui::Point<Pixels>) -> bool {
        !self.hidden.get() && self.bounds.get().is_some_and(|b| b.contains(&point))
    }

    /// The first page has started to show, so the view may appear.
    pub fn mark_committed(&self) {
        self.committed.set(true);
    }

    /// Whether the view has been given a frame yet.
    pub fn placed(&self) -> bool {
        self.frame.get().is_some()
    }

    /// Hide while GPUI draws something that would overlap the pane: GPUI cannot draw over
    /// the web view. Hiding a focused web view returns keyboard focus to GPUI.
    pub fn set_hidden(&self, hidden: bool) {
        let hidden = hidden || self.frame.get().is_none() || !self.committed.get();
        if self.hidden.replace(hidden) == hidden {
            return;
        }
        self.view.setHidden(hidden);
        if hidden {
            self.release_focus();
        }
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
    pub fn sync_marks(&self, keep: &[(String, usize)], next: usize) {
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
            self.view.removeFromSuperview();
            // If the web view held first responder, AppKit fell back to the window itself.
            if let Some(window) = self.host.window() {
                window.makeFirstResponder(Some(&self.host));
            }
        });
    }
}
