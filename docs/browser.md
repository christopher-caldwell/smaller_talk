# Browser pane

An optional web view beside the chat. Point at an element or drag over an area, write a comment, and send the comments to the agent with a screenshot each. The feature is off by default and needs macOS 14 or later.

## Use

1. Turn on **Settings → Browser → Browser pane**. The **Toggle Browser** menu item and Cmd+Shift+B appear only while the setting is on.
2. Open the pane with Cmd+Shift+B. The first time, it opens beside the active chat on a blank page with the address field focused; nothing is loaded until you enter an address. `localhost`, `127.0.0.1` and `[::1]` load over HTTP and other hosts over HTTPS. Text that is not an address is sent to DuckDuckGo as a search. Drag the divider to resize.
3. Click **Annotate**. Hover outlines the element under the pointer. Click to comment on that element, or drag more than a few pixels to comment on an area. Enter saves, Escape cancels; an empty comment is not saved. Each saved comment gets a numbered pin and a full-resolution screenshot of the visible page, pins included. A message can carry up to 50 annotations.
4. The composer shows **N annotations**. Open it to see each comment's thumbnail, number, label and text, edit a comment in place, or delete it. A comment keeps its number for as long as it is in the draft, so its pin, its screenshot and its heading in the sent block always agree; deleting one leaves a gap.
5. Send. The prompt carries your text, then a `# Browser comments:` block describing each target, and one image per comment (`Browser comment N.png`). The transcript shows your text, the images and an annotation chip, not the block itself. You can send comments with no typed text. If a send fails, the composer gets back your typed text and the images; the block is added again when you resend while those images are still attached.
6. Close the pane with Cmd+Shift+B or the × button. Closing discards the page and its history; cookies and logins remain. The last address is remembered until the app quits, so reopening the pane loads it again.

Clicking anywhere outside the page (the composer, a comment editor, any control) moves typing back to the app. A chat started by a message with comments and no typed text is named after its first comment.

Annotations belong to the chat that was active when they were made and stay in its draft until sent or deleted. They are not saved across restarts.

## Security

Pages cannot add or change comments. The annotation script and its message handler run in Smaller Talk's own WebKit content world: the page shares the DOM but cannot call the script, read its globals, or post to the handler. The script acts only on real (trusted) input events, and the app accepts a comment only while annotation mode is on. The benchmark's mouse-less save path exists in the script only when the app runs under the benchmark driver. Page text and URLs in the block are marked as untrusted evidence for the model.

## Memory design

- With the setting off there is no command, menu item or WebKit object. With it on, nothing is created until the pane opens.
- Closing stops loading, removes the script message handler, user scripts and delegates, removes the view, and drops every WebKit object. WebKit's helper processes then exit on their own.
- The pane uses its own identified `WKWebsiteDataStore` and never the default store.
- Snapshots are encoded by ImageIO straight to PNG files in attachment storage on a background thread, with a 160×120 thumbnail. No decoded image is kept; an annotation holds its comment, target description and file paths.
- There is one web view, no tabs, and no console, network or history capture.

GPUI cannot draw above a native view, so the web view is hidden whenever a menu, popover, settings, a management view or an overlay could cover it, and while the divider is being dragged.

## Comments block

The block follows ChatGPT's browser-comment format. For each comment it lists the node position (elements only), a warning that page content is untrusted, the page URL, the frame, the target text, selector and path, the area rectangle for areas, the screenshot reference, and the comment. Only the top document is annotated; iframes and shadow DOM content are selected as their host element.

## Benchmark

`just bench --browser` runs the browser scenario on its own: open a 600-card local page, save ten annotations, close and wait for WebKit's processes to exit, repeat the open and close ten times with one annotation each, then send everything through the Codex playback fixture and verify the stored message and images. See [Memory benchmark framework](memory-benchmark.md#browser-pane).

## Limits

- macOS only. Older macOS versions show the setting as unavailable.
- Tooltips can still appear under the web view.
- Annotations are kept in memory only and are lost when the app quits.
- Only the top document is annotated.
