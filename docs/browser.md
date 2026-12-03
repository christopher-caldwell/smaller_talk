# Browser pane

An optional web view beside the chat. Point at an element or drag over an area, write a comment, and send the comments to the agent with a screenshot each. The feature is off by default and needs macOS 14 or later.

## Use

1. Turn on **Settings → Browser → Browser pane**. The **Toggle Browser** menu item and Cmd+Shift+B appear only while the setting is on.
2. Open the pane with Cmd+Shift+B. It opens beside the active chat at `https://example.com/`. Type an address or a search in the toolbar; `localhost`, `127.0.0.1` and `[::1]` load over HTTP, other hosts over HTTPS, and anything that is not an address searches DuckDuckGo. Drag the divider to resize.
3. Click **Annotate**. Hover outlines the element under the pointer. Click to comment on that element, or drag more than a few pixels to comment on an area. Enter saves, Escape cancels; an empty comment is not saved. Each saved comment gets a numbered pin and a full-resolution screenshot of the visible page, pins included.
4. The composer shows **N annotations**. Open it to see each comment's thumbnail, label and text, edit a comment in place, or delete it. Deleting renumbers the remaining pins.
5. Send. The prompt carries your text, then a `# Browser comments:` block describing each target, and one image per comment. The transcript shows your text, the images and an annotation chip, not the block itself. You can send comments with no typed text.
6. Close the pane with Cmd+Shift+B or the × button. Closing discards the page and its history; cookies and logins remain.

Annotations belong to the chat that was active when they were made and stay in its draft until sent or deleted. They are not saved across restarts.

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
- A comment's screenshot keeps the pin number it had when it was taken; deleting an earlier comment renumbers the pins and the block but not older screenshots.
- Retrying a failed send restores the raw block into the composer.
- Tooltips can still appear under the web view.
