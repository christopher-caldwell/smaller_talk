# Local panels

[Compare surfaces, lifecycle and isolation checks](extensions.md)

An opt-in way to open one page served by a local program you trust, beside a chat, and to copy text from it into that chat's draft. Smaller Talk does not know what a panel is for. Nothing is loaded from projects, and nothing runs until you open a panel. The program runs as your user without a sandbox, so only install programs you trust. This is separate from the [browser](browser.md) setting and from the [local chat extension](chat-extension.md), which supports optional pairing.

## Install a panel

Write `panels/<id>.json` in the [data folder](chat-workspace.md#local-data) (`SMALLER_TALK_DATA_DIR` if set):

```json
{"id": "my-panel", "name": "My panel", "command": "/absolute/path/to/executable", "args": ["optional"]}
```

- `id`: 1 to 64 letters, digits, `.`, `_` or `-`. The file must be named `<id>.json`.
- `name`: up to 80 characters on one line. It labels the menu entry, the pane and quoted text.
- `command`: an absolute path to an executable file. `args`: strings.
- `icon` (optional): the menu icon. `"cube"` draws a cube. Leave it out for the generic panel icon; a name this version does not know also gets the generic icon. It is a name, never a file path or image. Versions before 0.9.6 reject a manifest that has this field.
- Unknown fields, relative paths and bad names are reported on stderr and that panel is left out. At most 32 are read.

Manifests are read at startup. Add, change or remove one and restart the app. Removing the file removes the menu entry; a panel already open keeps running until you close it.

To install a packaged panel from the composer instead, see [installing extensions](extension-install.md).

## Open and close

Open the **Pane layout** menu (the panes button at the top of a chat). Each installed panel is listed as **Open name**. The focused chat needs a project with an existing folder. You can open a panel before sending the first message. Attached context stays with the draft until sent or discarded. The panel does not need the browser setting, but it needs a macOS version the browser supports.

- One panel at a time. If the ordinary browser is open, or another panel is, you are told to close it first; nothing is replaced.
- The pane appears when the program reports its page. If it has not within 10 seconds, it is closed with a message.
- The pane has back, forward, reload and close. It has no address bar and no annotation button, and you can close it from the Pane layout menu.
- The panel belongs to the chat it was opened for. It stays open, with its page and width, while that chat is visible in any split pane. Focusing or typing in another pane does not move it: attachments, inserted text, marks and reviews still go only to its own chat, and the panel's toolbar names that chat.
- It is closed, and its program told to exit, when you close it, its chat leaves the screen (another chat takes its pane, or its tab or pane is closed, or the chat is deleted), the program ends, or the app quits. Paired programs can opt into the same-project exception below.

## Program interface

The program starts with its own folder as the working directory and only `HOME`, `PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin` and `LANG=en_US.UTF-8`. stdin and stdout carry one JSON object per line, UTF-8, at most 64 KiB per line. stderr is discarded; it is never read as protocol.

Host to program, once, then stdin stays open:

```json
{"type":"open","protocol":1,"project":"/absolute/path/to/project"}
```

An unpaired program receives only the object above by default. Set `"include_chat_id": true` in its manifest to receive a `chat` UUID on open. A new draft reserves that UUID through its first send. Discarding the draft retires it. This option supplies no title or thread metadata.

With [explicit pairing](chat-extension.md#optional-panel-pairing), a panel uses the connected project’s conversation protocol instead. The host adds `threads` (up to 128 recent thread keys in this chat, newest first). For a saved chat it also sends `chat` (ID) and `chat_title` (first 160 characters). No protocol exposes the chat transcript or draft.

After a user asks to visit a conversation, the paired program can emit `{"type":"open_thread","thread":"task-41","request":"q-1"}` after ready. The optional request opens the reply field for one unanswered question. Without it the host navigates to the chat without opening a reply. The assistant composer keeps its destination. Use `inbox` to access legacy requests. An unknown mapping or stale question cannot redirect input to another chat. By default, on a chat change the host closes this instance and starts a fresh one, adding `selected_thread` to its open message. Reconstruct the selected view from saved state. Opening a conversation never submits a reply.

### Keep a paired panel open across chats

When a paired open includes `"focus":0`, the program may include `"scope":"project"` in its ready message. The webview stays mounted as the user changes conversations within the bound project. Leaving the project closes it. In a split window it stays with its chat while that chat is visible, and follows the focused chat only once it is not. For each change the host sends a newer focus number on stdin, for example `{"type":"focus","focus":1,"chat":"…","chat_title":"…"}`. Unsaved chats omit both chat fields. Only the latest focus matters and intermediate updates may be skipped.

Echo the focus captured at the user's click on every titled draft and open_thread message. The host ignores stale destinations. For a newly created thread, an open_thread without a request can wait for the first matching extension event. Changing chat cancels that pending navigation. An extension cannot open arbitrary chat IDs.

A titled draft can include an optional `prompt` of up to 400 UTF-8 bytes on one line, with no leading slash or dollar signs. It seeds an empty assistant composer. The existing draft wins if occupied. Attaching context never sends a message. The host owns placement, including the persistent question and reply controls above the composer.

Program to host (unknown fields are ignored; flush after each line):

```json
{"type":"ready","url":"http://127.0.0.1:49152/"}
{"type":"draft","text":"plain text"}
{"type":"draft","title":"Item 42","text":"snapshot to attach"}
{"type":"error","text":"short message"}
```

- `ready`: once. The address must be exactly `http://127.0.0.1:PORT/`: the literal IPv4 loopback address, an explicit port 1 to 65535 and the root path. Anything else is ignored.
- `draft`: only after `ready`, and only when you asked the panel to add something (for example with a button in the page). At most 8192 UTF-8 bytes of non-blank text with only newlines and tabs as control characters.
- `error`: one line, at most 200 characters. It shows in the pane.
- Invalid lines are ignored; after 20 the panel is closed.

To close, the host closes stdin. The program should exit promptly; after 2 seconds it is killed. Closing never waits on the program in the window's thread. If stdout ends, the panel closes with a message.

## What a panel can and cannot do

- An optional single-line `title` (1–160 characters) attaches the text as a snapshot in the saved draft. Each attachment is a small pill above the composer. Pills size to their text, wrap, and scroll after a few rows. Select one to inspect the text or × to remove it. A numbered Model View annotation shows its comment on hover, and has edit and remove buttons. Identical snapshots appear once. On send the host quotes the text with its source. Older hosts ignore the title and insert text directly.
- Untitled drafts are appended to the focused chat's composer in one undoable edit, after any existing draft, headed `Text from name (local panel):` with every line prefixed `> `. Each `$` is escaped so the text cannot create a skill mention or start a command. Your draft, attachments, mentions and annotations are kept, and the composer is focused so you can edit it.
- Nothing is sent, queued or answered. Sending stays your action.
- The page can run its own scripts but has no way to call the app: the only input the app trusts is the program's stdout. Page scripts cannot insert drafts. Like any browser page it can follow links, and the host does not restrict where.
- Events from a closed panel, an older panel or a chat that is no longer on screen are ignored. If the draft cannot take the text right now, a message says so and nothing is lost silently.

## Try it with the test fixture

`crates/desktop/tests/fixtures/local_panel.py STATE_DIR` is a standalone program that knows nothing about this app. Install a manifest for it with `STATE_DIR` as its argument; lines appended to `STATE_DIR/inject.jsonl` are forwarded to the host, and `STATE_DIR/mode` picks failure behaviors (see its header). The tests are `cargo test -p smaller-talk-desktop --test local_panel` and the `shell::panel` unit tests.

### Model View preview annotations

The manually opened `model-view` panel with `include_chat_id` receives a
complete `marks` message when its chat's draft selections change or the user
clicks an annotation. The ordered `keys` array contains local selection IDs.
The optional `review` pair contains a selection ID and its displayed number.
Only a new `generation` requests a review. Repeated snapshots with the same
generation update numbering without reopening a dismissed selection.
The panel checks the model, edit, mesh and geometry against its own history.
This channel carries no chat transcript and does not submit a message.

Model View's standard chat registration passes the panel script, `--store`
and an absolute directory. The host formats complete Model View quotes for
display and passes only selection IDs to the panel for review. The original
quote, including the path and guide instruction, stays in the message.
Draft edits require that registration and a matching snapshot path. The
editor derives the file from the registered store, verifies its content ID
and checks the chat binding and edit mesh in the store's read-only SQLite
connection. It saves a new content-addressed packet with only the comment
changed. Missing, stale and older random-ID preview selections must be
reattached to edit them. The project picker does not enable chat-bound edits.
