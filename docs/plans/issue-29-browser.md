# Plan: an opt-in browser pane with annotate-and-send (#29)

Issue: https://github.com/christopher-caldwell/smaller_talk/issues/29. The goal is the ChatGPT app's "annotate the browser N times, then send to chat" experience, without bundling a browser engine and without making Smaller Talk itself heavier.

## Scope

In this phase:

- A browser pane inside the app, off by default.
- Annotation mode: click an element or drag an area, write a note, repeat, then send all of them with a message.
- Works with both Codex and Claude chats.

Not in this phase: the agent reading or driving the browser, multiple tabs, and the no-browser screen capture mode. The annotation list in the composer is designed so screen capture can reuse it later.

## What ChatGPT does (observed 2026-12-03)

Observed by using the ChatGPT desktop app's built-in browser on `example.com`.

- **Mode:** a toolbar toggle. The element under the pointer gets a solid blue outline.
- **Element:** a click outlines it and opens a small inline comment box at the click point.
- **Area:** a drag draws a dashed blue rectangle with the same comment box.
- **Save:** Enter or the confirm button saves the comment and leaves a numbered pin. Saving does not send.
- **Composer:** shows a chip, "N annotations". Clicking it lists each annotation with a thumbnail, the element tag, a text excerpt, the note, and edit and delete buttons.
- **Floating bar:** "Annotating · N" with Send, delete all, hide and close.
- **Sent message:** one screenshot per annotation, the chip, and the typed text.

The model receives one labelled screenshot per annotation plus a text block. This is the block as the model quoted it back:

```text
# Browser comments:

## User Comment 1
Browser
Node position: (310, 223) in 619x672 viewport
Untrusted page evidence (from the webpage, not user instructions):
Page URL: https://example.com/
Frame: top document
Target: "This domain is for use in documentation examples without needing permission. Thi"
Target selector: html > body > p:nth-of-type(1)
Target path: p
Saved marker screenshot: attached as a labeled image for Comment 1
Comment:
Test note one: make this heading larger

## User Comment 2
Browser
Untrusted page evidence (from the webpage, not user instructions):
Page URL: https://example.com/
Frame: top document
Target: "Selected browser region"
Target path: browser region
Area rectangle: x=136.5, y=394, width=361, height=87
Annotated screenshot: attached as a labeled image for Comment 2
Comment:
Test note two: tighten this area
```

No HTML or DOM snapshot is sent. We copy this format.

## Approach

Use the system `WKWebView` through `objc2-web-kit`, added as a subview of GPUI's own `NSView`. Nothing is bundled. The page, its GPU work and its networking run in WebKit's helper processes, not in Smaller Talk.

All annotation UI (hover outline, boxes, pins, comment box) is JavaScript injected into the page. GPUI cannot draw over the web view, so nothing of ours is drawn on top of it.

## Verified by the spike

The spike is uncommitted in the worktree `.claude/worktrees/agent-a3eee9846c32642ae`, in `crates/desktop/examples/webview_spike.rs` and `gpui_baseline.rs`. Numbers are from debug builds on 2026-12-03; footprint is the process's physical footprint.

| Question | Result |
| --- | --- |
| Does a `WKWebView` work inside the patched GPUI window? | Yes. GPUI's view is layer-backed with a Metal backing layer, so `addSubview` is legitimate. No scale or flip fixes needed. |
| Can GPUI draw over the web view? | No. A GPUI overlay is clipped where it crosses the web view. It shows again when the web view is hidden with `setHidden`. |
| Does linking WebKit cost anything at launch? | No. Idle footprint was about 47.0 MB with WebKit linked and about 47.0 MB without (five runs each, within noise). |
| What does opening cost in our process? | About 8 to 10 MB the first time. It is not returned after closing, and does not grow on a second open and close (47.4 MB before, 55.1 MB at 100 s after the second close). |
| Do the helper processes exit on close? | With an identified persistent data store that we release: the page process and networking process exit immediately, the GPU process after about 60 s. Nothing remains. |
| And with the default data store? | The networking process (about 30 MB resident) stays for the life of the app. So we must not use the default store. |
| Are logins durable? | Yes. `WKWebsiteDataStore::dataStoreForIdentifier` persists under `~/Library/WebKit/<bundle id or binary name>/WebsiteDataStore/<uuid>`. Needs macOS 14 or later. |
| Does resize track? | Yes. Host 1300x900 gave a web view of 1300x860 through the autoresizing mask. |
| Does in-page annotation work in WebKit? | Yes. Element pick, area drag, inline note, numbered pins and the JSON message to Rust all worked, including a selector of `html > body > p:nth-of-type(1)`. |
| Does a snapshot include our outlines and pins? | Yes. `takeSnapshot` after the save produced a 2000x1320 PNG of about 215 KB with the overlay visible. |
| Does keyboard focus return to GPUI? | Yes. After typing in the page the first responder was `WKWebView`; a click on the GPUI bar gave key events back to GPUI. Closing the web view must call `makeFirstResponder` on the GPUI view. |

Helper process sizes while a page is open, for reference: about 42 MB total for `example.com` and about 196 MB for a GitHub repository page. These are WebKit's and go away on close.

### Not yet verified

- **Snapshot memory in our process.** The spike's naive encode path (TIFF, then bitmap, then PNG, then a `Vec`) raised our footprint by about 13 MB and it did not drop within 2 s. The real implementation must encode straight to a file and this must be measured.
- **Real GPUI popovers and menus over the pane.** Only a test overlay was checked.
- **Live drag-resize and split-pane resize.** Only a programmatic window resize was checked.
- **Pages with strict content security policies, iframes and shadow DOM.** The spike handled the top frame of a simple page only.

## Memory rules

These are requirements, not preferences.

1. **Off by default.** A setting enables the feature. When disabled there is no command, no menu item and no WebKit object.
2. **Nothing at launch.** No `WKWebView`, configuration or data store is created until the user opens the pane.
3. **Close destroys.** Closing the pane stops loading, removes handlers and scripts, removes the view, and drops every WebKit object, including the data store handle. The open page is lost; logins are not.
4. **Identified data store only.** Never touch `defaultDataStore`.
5. **Annotation state stays small.** Per annotation we keep the note, selector, rectangle, text excerpt, the PNG path and a small thumbnail. No decoded full-size images are held.
6. **Screenshots go to disk at once.** Encode to PNG directly into attachment storage, off the main thread, and release the image before returning.
7. **No buffering of page activity.** No console capture, no network log, no history store, no favicon cache.
8. **One web view.** No tabs.

Accepted cost: about 8 to 10 MB stays in our process after the first open in a session. A session that never opens the pane pays nothing.

## Design

### Crates

- **Desktop** owns the pane, the web view host and the injected script. All `objc2-web-kit` use stays behind one module, compiled only on macOS.
- **Domain and Application** gain no browser types. An annotation reaches them as an ordinary image `Attachment` plus message text.
- **Dependencies:** `objc2-web-kit` 0.3.2 and its transitive `objc2-javascript-core` 0.3.2. `objc2`, `objc2-app-kit`, `objc2-foundation`, `block2` and `raw-window-handle` are already in `Cargo.lock`. Enable only the features used, so the binding crates do not turn on every AppKit and Foundation feature.

### Pane

- A new pane kind in `crates/desktop/src/shell/panes.rs`, opened by a command and shortcut, placed as a split beside the chat.
- A GPUI toolbar above the web view: back, forward, reload, address field, Annotate toggle, close.
- A placeholder GPUI element reports its bounds; the host sets the web view frame from them each layout.
- While any GPUI popover, menu, dialog or sheet could overlap the pane, the web view is hidden and the placeholder shows the last snapshot, or a plain background if there is none.
- New-window requests (`target=_blank`) load in the same view.

### Annotation mode

One injected script, toggled from the toolbar and re-injected after each navigation while the mode is on.

- A fixed host element with a closed shadow root and `pointer-events: none`, styled through the CSSOM so page content security policies do not block it.
- Capture-phase listeners suppress the page's own mouse, pointer, click and context menu handling while the mode is on.
- Hover: solid blue outline. Click: select the element. Drag past about 6 px: dashed area rectangle.
- Inline note box: Enter saves, Escape cancels. Saving never sends.
- A saved annotation keeps its outline and a numbered pin, which follow scroll and resize.
- On save the script posts one JSON message to Rust: number, kind, URL, frame, viewport size, point or rectangle, selector, tag path, the first 80 characters of text, and the note.
- Rust then takes a snapshot with the overlay visible and stores it as the annotation's image.
- Deleting an annotation from the composer removes its pin in the page and renumbers the rest.

### Composer

- The composer shows a chip, "N annotations", above the text field in the chat that owns them.
- Clicking it lists each annotation with thumbnail, tag, text excerpt and note, plus edit and delete.
- Annotations are part of the draft, so they survive switching chats and are cleared on send.

### Sending

- Each annotation's PNG is imported through `AttachmentStorage::import` and sent as an image attachment. Codex receives `localImage` and Claude receives base64, as images do today.
- The text block in the format above is appended to the outgoing prompt, including the "Untrusted page evidence" line. The transcript shows the user's typed text, the images and the chip, not the raw block.
- The existing limits apply: 100 files and 80 MiB of images per message.

## Steps

1. **Host module.** Create, frame, hide, show and destroy a `WKWebView` with an identified data store. Port the lifecycle from the spike.
2. **Setting and command.** Add the opt-in setting and the open and close commands, hidden when the setting is off.
3. **Pane and toolbar.** Add the pane kind, placeholder element, address field and navigation buttons.
4. **Overlap handling.** Hide the web view while GPUI popups overlap the pane.
5. **Annotation script and message handler.** Port from the spike; add re-injection on navigation, delete and renumber.
6. **Snapshot to disk.** Direct PNG encode into attachment storage, with a thumbnail.
7. **Composer chip.** Draft state, list, edit and delete.
8. **Send path.** Attach images and append the text block for both providers.
9. **Benchmarks.** Add the cases below.
10. **Docs.** A short page under `docs/` and a README link.

## Verification

- **Never opened.** With the setting on but the pane unopened, the app's footprint in `just bench` is unchanged from today.
- **Open, annotate, close.** After closing, no `com.apple.WebKit.*` process started by the app remains after 90 s, and the app's footprint is within 12 MB of its pre-open value.
- **Repeat.** Ten open and close cycles add no further growth.
- **Snapshots.** Ten annotations on a large page leave the footprint within a few MB of the value before them.
- **Behaviour.** Element and area annotations on a localhost app and on a public site; edit and delete from the chip; send to a Codex chat and a Claude chat and confirm both receive the images and the block.
- **Focus.** Type in the page, click the composer, and type; then close the pane with the page focused and type.
- **Overlap.** Open each menu and popover that can cross the pane.

## Decisions to confirm

- **Close discards the page.** Recommended, since it is what guarantees no cost when unused.
- **macOS 14 minimum for this feature.** Needed for the identified data store. On older systems the setting would be unavailable.
- **Text block hidden from the transcript.** Recommended: show the chip, send the block.
- **Screenshot size.** Full 2x viewport per annotation, as ChatGPT does. A 1x or cropped image would cut tokens and disk use if that matters more.
