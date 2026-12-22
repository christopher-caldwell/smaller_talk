# Local chat extension

[Compare surfaces, lifecycle and isolation checks](extensions.md)

An opt-in way for one local program you trust to send plain-text updates and questions to a default chat or explicitly routed conversations, and to receive your typed answers. It is off unless the file below exists. Nothing is loaded from projects, the protocol uses local pipes, and it exposes only targeted answers to the program. The executable runs as your user without a sandbox. It can access local files and the network independently, so only configure trusted programs.

## Turn it on

Create `chat-extension.json` in the [data folder](chat-workspace.md#local-data) (`SMALLER_TALK_DATA_DIR` if set):

```json
{
  "id": "my-extension",
  "chat": "6f1d6c0e-0000-0000-0000-000000000000",
  "command": "/absolute/path/to/executable",
  "args": ["optional", "arguments"]
}
```

- `id`: 1 to 64 letters, digits, `.`, `_` or `-`. The app, not the program, supplies it with every stored request.
- `chat`: the id of one existing chat (the sidebar's chat id, as stored in `chats.sqlite3`).
- `command`: an absolute path to an executable file you chose. It is started with a cleared environment (only `PATH=/usr/bin:/bin`), its own folder as working directory, stdin and stdout piped, stderr discarded.
- Unknown fields, a relative path, a missing executable or a missing chat are reported on stderr and the extension does not start. Remove the file and restart to turn it off.

The app starts the program at launch and closes its stdin at quit (killing it after two seconds). If it exits, it is started again after 1 s, doubling to 30 s. If it sends 20 invalid lines in one run it is stopped until the app restarts.

A packaged helper can be [installed from the composer](extension-install.md) without this file. A `chat-extension.json` you wrote takes precedence.

## Wire format

One JSON object per line, UTF-8, at most 64 KiB per line. Unknown fields are ignored. The program cannot change its transport binding.

Program to app:

```json
{"type":"request","id":"q-1","kind":"question","author":"Build bot","text":"Ship it?"}
{"type":"request","id":"e-9","kind":"event","author":"Build bot","text":"Build 41 finished."}
{"type":"ack","id":"q-1"}
```

- `id`: opaque, 1 to 128 printable ASCII characters without spaces. It identifies the request across restarts.
- `kind`: `event` (read only) or `question` (one reply).
- `author`: up to 80 characters. `text`: up to 8 KiB of plain text; newlines and tabs only.
- `ack` confirms the program has the answer to `id`.

App to program:

```json
{"type":"hello","protocol":1}
{"type":"answer","id":"q-1","text":"Yes"}
```

## Optional panel pairing

To enable conversation routing, add `"panel": "my-panel"` to the chat extension configuration, matching the installed [local panel](local-panel.md) id. Restart the app. Only pair programs you trust. This grants the chat program permission to create empty chats and address existing chats in the configured chat’s project. The named panel can see the focused chat’s ID, title and recent thread keys in that project and open a known thread. Remove the field and restart to disable further routing. Unpaired installations retain the single-chat protocol.

```json
{"type":"request","id":"q-41","kind":"question","author":"Build bot","text":"Which profile?","thread":"build-41","destination":"new","thread_title":"Investigate build 41"}
```

- Every routed request carries a `thread` key (same limits as request IDs, excluding reserved `inbox`) and a `destination` of `new` or a saved chat UUID. An optional single-line `thread_title` of up to 80 characters names a new conversation. The default is the request author.
- The first delivery saves the association and first request together. Retrying `new` reuses the conversation. The destination is immutable. Removed chats cannot be recreated by replay. A different project, an archived destination or an unknown UUID cannot receive a new routed request.
- Keep request IDs unique across threads. Conversation routing never changes the IDs used for replies and acknowledgments. The panel can open a thread while the chat program still has a retained request for it. Delivery and refresh run asynchronously. If the panel opens too early, retry after the request appears.

## Behavior

- Questions, progress and answers share the chat timeline with model messages. By default these records stay local. A paired installation can set `"share_thread_history": true` in chat-extension.json. When a model turn starts in a conversation created by that extension, the provider receives recent events, questions and direct replies as quoted data, including records saved before restart. Each field is limited to 2 KiB and the recent records to about 8 KiB. The scope follows the conversation. If the same extension routes a second thread into its dedicated chat, both threads are included and the newest message is labeled. Ordinary chats and the configured transport chat stay manual. No event starts a model turn. Remove the flag and restart to stop adding snapshots. Previously shared text may remain in provider sessions. Only a direct answer is delivered to the program.
- The chat composer always addresses your assistant. A question arriving or opening a conversation cannot redirect it. **Ask assistant** adds the question as a removable attachment and suggests a prompt only when the draft is empty. The model receives it only when you send the message.
- The open question stays in a separate card above the composer. While the question is the last row and the transcript follows the bottom, the card shows only the controls. Scrolling back or receiving a newer message restores the question in the card. **Reply** opens a dedicated text field. **Send reply** or Return in that field delivers the answer to that request without invoking a model. **Hide** or Escape collapses the field. Unsent replies survive switching questions and chats in memory until you quit. If there are several questions, use the counter to cycle through them or **Reply to this question** in the transcript.
- Submitted answers are saved before delivery. A pending reply shows **Waiting for delivery** until acknowledged.
- If the program is down, the reply stays saved and is sent when it reconnects. Answers are repeated on every (re)connection (an answer saved just as the program connects may arrive twice) and whenever the program asks the same question again, until acknowledged, so the program must treat an `answer` for an id it already handled as a duplicate and acknowledge it again.
- Everything is scoped to the configured `id` and `chat`: request ids only need to be unique within that pair. If you change either one, earlier requests stay with their old pair (an id sent again under the new pair is a new request) and are not shown, answered or acknowledged from the new one.
- Send each request as often as you like. A request id already stored is not shown again. After a relaunch, send unresolved questions again: they keep their place and any saved answer.
- Limits: 100 unanswered questions; the newest 500 requests are kept (older events and resolved questions are dropped, so a very old id sent again would show again); the transcript includes retained requests and their answers in chronological order. Invalid lines and acknowledgments of unknown or unanswered requests count toward the 20-line limit.

## Try it with the test fixture

`crates/desktop/tests/fixtures/chat_extension.py` is a standalone program that knows nothing about this app. Given a state folder it sends the lines in `script.jsonl`, logs what it receives to `received.jsonl`, and acknowledges answers.

```sh
export SMALLER_TALK_DATA_DIR=$(mktemp -d) state=$(mktemp -d)
printf '%s\n' '{"type":"request","id":"q1","kind":"question","author":"Demo","text":"Which colour?"}' > "$state/script.jsonl"
just db-setup
# An empty chat to bind (no provider is involved); or read an existing id from `SELECT id, title FROM chats`.
chat=$(uuidgen | tr A-Z a-z)
sqlite3 "$SMALLER_TALK_DATA_DIR/chats.sqlite3" "INSERT INTO chats (id, title, created_at) VALUES ('$chat', 'Extension demo', strftime('%s','now') * 1000)"
cat > "$SMALLER_TALK_DATA_DIR/chat-extension.json" <<JSON
{"id":"fixture","chat":"$chat","command":"$PWD/crates/desktop/tests/fixtures/chat_extension.py","args":["$state"]}
JSON
just run    # the question appears under that chat; Reply, then check $state/received.jsonl
```

Automated coverage: `cargo test -p smaller-talk-desktop --test chat_extension` (real SQLite, the fixture process, relaunch while pending) and `cargo test -p smaller-talk-desktop --bin smaller-talk-desktop shell::extension` (the timeline and composer routing paths in the real view).
