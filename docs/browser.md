# Browser pane

An optional web view beside the chat. Point at an element or drag over an area, write a comment, and send the comments to the agent with a screenshot each. The feature is off by default and needs macOS 14 or later.

## Use

1. Turn on **Settings → Browser → Browser pane**. The **Toggle Browser** menu item and Cmd+Shift+B appear only while the setting is on.
2. Open the pane with Cmd+Shift+B. The first time, it opens beside the active chat on a blank page with the address field focused; nothing is loaded until you enter an address. `localhost`, `127.0.0.1` and `[::1]` load over HTTP and other hosts over HTTPS. Text that is not an address is sent to DuckDuckGo as a search. Drag the divider to resize. The pane goes down to 240 points and the chat keeps at least 360; a window too small for both splits the room between them. Under 360 points, **Annotate** moves to its own row below the address.
3. Click **Annotate**. Hover outlines the element under the pointer. Click to comment on that element, or drag more than a few pixels to comment on an area. Enter saves, Escape cancels; an empty comment is not saved. Each saved comment gets a numbered pin and a full-resolution screenshot of the visible page, pins included. A message can carry up to 50 annotations.
4. The composer shows **N annotations**. Open it to see each comment's thumbnail, number, label and text, edit a comment in place, or delete it. A comment keeps its number for as long as it is in the draft, so its pin, its screenshot and its heading in the sent block always agree; deleting one leaves a gap. Pins of annotations that start at the same corner sit side by side.
5. Send. The prompt carries your text, then a `# Browser comments:` block describing each target, and one image per comment (`Browser comment N.png`). The transcript shows your text, an annotation chip and the images as a row of small tiles, not the block itself; click a tile to see the image large, and click again or press Escape to close it. You can send comments with no typed text. If a send fails, the composer gets back your typed text and the images; the block is added again when you resend while those images are still attached.
6. Close the pane with Cmd+Shift+B or the × button. Closing discards the page and its history; cookies and logins remain. The last address is remembered until the app quits, so reopening the pane loads it again.

Clicking anywhere outside the page (the composer, a comment editor, any control) moves typing back to the app. A chat started by a message with comments and no typed text is named after its first comment.

A pin and outline follow their target as the page moves it. They are drawn only on the page where the comment was made, and hidden while the target is removed or hidden; the comment and screenshot stay in the draft. A `#section` anchor counts as the same page, while a change of path, query or `#/route` does not. A target that the page rebuilds is found again only if it is identical and in the same place. Loading a new document discards the outlines.

Annotations belong to the chat that was active when they were made and stay in its draft until sent or deleted. They are not saved across restarts.

## Security

Pages cannot add or change comments. The annotation script and its message handler run in Smaller Talk's own WebKit content world: the page shares the DOM but cannot call the script, read its globals, or post to the handler. The script acts only on real (trusted) input events, and the app accepts a comment only while annotation mode is on. The benchmark's mouse-less save path exists in the script only when the app runs under the benchmark driver. Page text and URLs in the block are marked as untrusted evidence for the model.

## Memory design

- With the setting off there is no command, menu item or WebKit object. With it on, nothing is created until the pane opens.
- Closing stops loading, removes the script message handler, user scripts and delegates, removes the view, and drops every WebKit object. WebKit's helper processes then exit on their own.
- The pane uses its own identified `WKWebsiteDataStore`. Offline benchmarks use a nonpersistent store.
- Snapshots are encoded by ImageIO straight to PNG files in attachment storage on a background thread, with a 160×120 thumbnail. No decoded image is kept; an annotation holds its comment, target description and file paths.
- There is one web view, no tabs, and no console, network or history capture.

The live page remains visible during divider drags and under the Pane layout, attachment (+), model, effort and permissions menus. Other menus, popovers, settings and management overlays can still hide the page.

## Comments block

The block follows ChatGPT's browser-comment format and adds what an agent needs to find the element in source. For each comment it lists the node position (elements only), a warning that page content is untrusted, the page URL and title, the scroll offset when the page is scrolled, the frame, and the comment. An element also gets:

- its text (or its label when it has none);
- a selector built from tags, ids and class names, starting at the nearest unique id, with `:nth-of-type` where siblings share a tag and `>>>` where it enters a shadow root;
- its markup: the full opening tag and the start of its content;
- its box in the viewport;
- a few computed styles (display, position, font, colors, margin, padding, radius), read while the pointer is over it, so hover styles apply.

An area gets its rectangle and the selector and text of up to eight elements inside it. It also gets the selector and opening tag of the closest element that holds all of them, whose classes usually carry the layout a comment about spacing refers to.

Clicking a shape inside an `<svg>` selects the svg, and an icon inside a link or button selects that link or button. Elements inside open shadow roots can be selected; a closed shadow root is selected as its host, and a frame as the frame element with the address it shows. The value of a password or hidden input is left out of the markup. Every page-supplied string is length-capped and kept on one line.

See the [memory benchmark scenario](memory-benchmark.md#browser-pane) for setup and measurements.

## Limits

- macOS only. Older macOS versions show the setting as unavailable.
- Tooltips can still appear under the web view.
- Annotations are kept in memory only and are lost when the app quits.
- Only the top document is annotated.
- A rebuilt target inside a shadow root is not found again. An area with nothing under it stays at its place in the document.
- A target scrolled out of view inside its own scrolling box, or covered by a dialog, keeps its outline.
