# Choosing and testing a local extension

This guide covers the macOS source tree through [PR 80](https://github.com/christopher-caldwell/smaller_talk/pull/80). Check the installed build before assuming it includes these changes. The [panel protocol](local-panel.md) and [chat protocol](chat-extension.md) define the exact fields, limits, setup and fixtures.

## Pick the smallest surface

| User intent | Surface | Lifetime and data flow |
| --- | --- | --- |
| Look at an existing page and point something out | [Browser and Annotate](browser.md) | User opens a URL. Annotation can include a screenshot and element context. Check the visible page for sensitive information |
| Explore a tool and discuss a selection | [Local panel](local-panel.md) | A trusted program receives a project folder and serves its own page. An explicit selection can contribute a snapshot to the focused draft |
| Receive an update or answer a specific question without invoking a model | [Local chat extension](chat-extension.md) | One trusted program uses an existing chat as its default and can optionally pair with one panel. The host persists requests and retries targeted answers until acknowledgment |

An application may benefit from both protocols. Set up by hand, they are installed separately; [`/extension`](extension-install.md) can install both from one package. They still run as separate programs with no shared session or implicit binding. A panel cannot address a chat by name. A request cannot open a panel. Neither protocol exposes transcript history to an extension. The host can [include local messages in model context](chat-extension.md#behavior) for extension-created chats when explicitly configured. Keep the composer, model selection, attachments, send decision and conversation in Smaller Talk.

## Know which action you are taking

| Gesture | Before Send | What reaches the program |
| --- | --- | --- |
| Titled panel draft | Compact chip. Click to inspect or × to remove. Stored with the draft. Identical source, title and text collapse to one chip | No host reply or chat history |
| Untitled panel draft | Attributed text appended as one undoable edit | No host reply |
| Ask assistant on an open question | Removable question attachment. Preserves any unsent direct reply | No answer |
| Send in the composer | Normal chat delivery includes the selected context. Titled snapshots become attributed plain text on enqueue | No targeted extension answer |
| Send reply on a question | A dedicated inline field keeps its own draft | An `answer` for one question. May be redelivered until `ack` |

A title is a display hint. Include enough identity and evidence in the text itself to stand alone. Older hosts may ignore the title. Distinct selections with the same display name need distinguishing text, such as an immutable revision or action ID. The host escapes skill syntax in quoted text. The content may still be misleading or instruct a model. Review it before sending.

## Lifecycle and routing

```text
Panel        open on user gesture → start helper → ready → selection → draft
             project scope → same-project chat change → focus update
             close / leave scope / quit → close stdin → helper exits

Chat         start with app → hello → request → persist card
             explicit reply → persist answer → deliver → ack
             disconnect before ack → reconnect → repeat the same answer
```

**Panel.** Install a manifest in the user's data folder, never by automatic discovery in a project. Up to 32 manifests are read on startup. Only one panel or ordinary browser can occupy the pane. A project folder is required. Unpaired panels also require a saved chat. Close the current pane before choosing the next. The helper has ten seconds to report ready. Bind output to the focused chat and the exact open instance. A paired panel can [opt into project scope](local-panel.md#keep-a-paired-panel-open-across-chats) to keep its view while changing conversations. Discard late events from a closed or replaced process. A reopened panel must reconstruct its view. It has no right to earlier drafts.

**Chat.** The host supplies the configured extension and chat identity to storage. Request IDs are scoped to that pair. Replaying an ID should represent the same logical request. Do not recycle one for a different question. Store authoritative results outside the delivery process and acknowledge duplicates safely. An acknowledgment confirms receipt according to the program's contract. It does not establish completion of a background job.

A pending question must remain reachable after a flood of events. The host shows the newest 50 requests plus all questions awaiting acknowledgment, limits unanswered questions to 100 and retains recent history up to the documented 500-request policy. Very old evicted IDs can reappear. Use stable IDs and meaningful milestones. Keep detailed logs in the tool that owns them.

A saved answer can arrive twice even without a crash. A delivery can race startup replay. Record the business effect before acknowledging, or have a durable way to recognize a replay. Route by request ID. Never guess from the last message or currently selected chat. A changed binding is a new destination, not a migration of old cards.

**Combining the two.** Treat the panel as disposable. If work must continue after it closes, let an independent controller own that work. Keep questions and receipts recoverable outside the webview. One project can have two chats. A matching project path cannot prove an intended recipient. To route separate conversations, explicitly [pair the extension with a panel](chat-extension.md#optional-panel-pairing). Keep the configured chat as the transport binding. Each request ID must be unique across all threads of that binding.

## Building a local helper

1. Read the matching protocol's first message. Reserve stdout for flushed JSON lines. Expect the host's restricted environment and an executable-relative working directory. Use absolute paths for dependencies. Avoid reliance on interactive shell settings. Host stderr handling is described in the protocol guides.
2. For a panel, serve only the resources the view needs on IPv4 loopback at an ephemeral port. A port alone is not credentials. Validate Host and Origin as appropriate, use a fresh page secret for API calls, keep secrets out of URLs and use a restrictive content security policy. Do not grant cross-origin access. Avoid network-loaded scripts.
3. Treat project contents and remote issue text as data. Render untrusted strings as text. Use bounded reads and check file ownership boundaries. Prefer a server-side selection ID over arbitrary client-supplied paths or a second fetch. Reject stale selections after refresh. Do not execute inspected source for a read-only viewer.
4. On an explicit gesture send the selected snapshot, bounded by UTF-8 bytes, with provenance. Make the action visible in a narrow pane. Show a useful error if the item has expired. Emitting a draft event does not prove host acceptance. The panel protocol has no acknowledgment.
5. Close sockets and finish promptly on stdin EOF. Bound any subprocess lifetime. The host can kill an unresponsive helper after two seconds. Do not detach a server just to keep a page alive. Do not let a viewer shutdown kill an unrelated controller.

These are recommendations for helper authors, not a sandbox enforced by the host. A manifest authorizes a local executable with user permissions. Such a process can independently read files and use the network. Review the executable and its dependencies. The web page itself has no native draft bridge. The helper is responsible for what it emits. Removing the manifest and restarting disables discovery, but previously stored content and independent work can remain.

## Repeat the two-extension experiment

Use a source build with [patched dependencies](../patches/README.md) and an isolated [data folder](development.md#run-locally). Set the environment before database setup and keep it in the same shell. Do not point a test build at a personal database. These commands prepare a fresh profile from the repository root.

```sh
export SMALLER_TALK_DATA_DIR="$(mktemp -d)"
mkdir -p "$SMALLER_TALK_DATA_DIR/panels"
just db-setup
```

For the protocol layer use the [panel fixture](local-panel.md#try-it-with-the-test-fixture) and [chat fixture](chat-extension.md#try-it-with-the-test-fixture). For the visual check, install two independently owned panel manifests as described in the panel guide. Give them distinct IDs, names and absolute executable paths. Use saved test chats in two projects. Empty drafts need no provider call. Use the fixture setup if a saved chat is needed without sending anything. Run `just run` from the same shell. Record the profile path before quitting that shell.

| Exercise | Expected observation |
| --- | --- |
| Start with both manifests, open the menu | Both entries appear. No helper starts until selected |
| Open A, type a short message, add the same selection twice | One inspectable chip. Original message unchanged. No automatic send |
| Type `abc` in an embedded text field, press Left, Right, Shift-Left, then `x`. Repeat in the chat composer | The arrows leave the byte count unchanged, then the selected letter is replaced to give `abx`. No control characters or edits in the other field |
| Change selection in A | Existing chip still describes the original item |
| Close A and open B | A exits. The chip remains. B gets the selected project only |
| Switch chats, including two on the same project | Old helper closes. Late output is ignored. Previous draft stays in its own chat |
| Quit while a panel is live, then reopen | Clean shutdown, no orphan helper. Saved draft and snapshot return. Ordinary browser does not inherit a dead loopback address |
| Remove A's manifest, restart, use B. Reverse the test | Each can run alone on the same binary. Previously saved context remains independent of its producer |
| Discuss a fixture question, then reply to it | The composer stays in place. Only submitting the separate reply field produces an answer |
| Restart with a question pending, then interrupt before ack | Card remains reachable. Same response ID is delivered again. The fixture should handle a duplicate without repeating work |

The first two independent panels used a remote issue snapshot and local source analysis. These exercised very different data paths without a domain-specific host patch. The trial verified closing, switching projects, restarting and uninstalling each panel independently. The table also includes regression targets for future changes. A successful panel test alone says nothing about question delivery or proof of destination.

## Native webview lessons

A native WKWebView sits above a conventional GPUI surface. Redirecting hit tests can protect against accidental clicks, but it cannot make a menu visible above the webview. Hiding every page for every popup broke visual continuity. A static screenshot could preserve appearance briefly but would freeze live work. Composition needs separate painting and correct input routing.

The [GPUI Fast change](https://github.com/christopher-caldwell/smaller_talk/pull/75) uses a native surface and an on-demand overlay. The Pane layout, attachment, model, effort and permission menus use this overlay with their dismissal backdrops. The divider resizes the live native view. Other overlays retain the [browser fallback](browser.md). Test the actual combination before claiming a new control overlays WebKit. Reuse the existing pane and release it on close. Do not create one webview for every installed extension.

| Measurement | Observation and implication |
| --- | --- |
| Isolated 1120 × 780 test | About 2.5 MiB retained by the control versus 33.7 MiB by composition after closing. A full-window overlay could survive the last native view |
| First optimization | About 5.6 MiB after closing, then 20.6 MiB after an ordinary host-only menu. Repeat the menu after close, not only the open/close cycle |
| Revised isolated renderer | About 5.7 MiB after that menu. Shrink idle backing, then use the base renderer when paint order allows. Preserve input protection and real layering when required |
| Real release replay | Independent run measured +7.06 MiB on close and another +0.42 MiB by the tenth close. The paired history retry ended about 6 MiB higher than main. An earlier replay timed out. These samples do not establish parity |

Use the [benchmark method](memory-benchmark.md) and compare the same window immediately before opening, after helper exit and after repeated cycles. The browser checks use 12 MiB on close and 3 MiB repeat tolerance. Keep host footprint separate from helper memory. A covered window can pause rendering. Record visibility, scale, focus, workload and build. Exercise dismissal without click-through, Escape, keyboard focus, reopening, annotation and teardown on app quit. Preserve pinned dependency patches and licensing when changing the renderer. These observations are not blanket performance, accessibility or IME guarantees.

## Code and checks

- [Panel process and validation](../crates/infrastructure/src/panel.rs), [chat transport](../crates/infrastructure/src/extension/mod.rs)
- [Panel session and tests](../crates/desktop/src/shell/panel.rs), [browser lifecycle](../crates/desktop/src/shell/browser_pane.rs), [composer chips](../crates/desktop/src/shell/composer_panel.rs), [question actions](../crates/desktop/src/shell/extension.rs)
- [Process tests](../crates/desktop/tests/local_panel.rs) and [chat persistence tests](../crates/desktop/tests/chat_extension.rs)

Run the focused checks after [dependency setup](development.md). The real-window steps above catch placement, focus and quit problems that protocol tests cannot.

```sh
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-desktop --test local_panel --test chat_extension
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-desktop --bin smaller-talk-desktop shell::panel
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-desktop --bin smaller-talk-desktop shell::extension
```
