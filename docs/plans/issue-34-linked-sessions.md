# Plan: linked sessions (#34)

Issue: https://github.com/christopher-caldwell/smaller_talk/issues/34. Research brief, written 2026-12-09. Nothing here is built. Line references are as of `fefc044`; each also names its function, so search by name if they have moved.

The goal: the agent in chat A can start chat B for a piece of work, end its own turn, and be woken with a short note when B finishes. B is an ordinary chat. It has its own transcript, provider, model and settings, and the user can open, steer, stop or archive it. It is not a subagent.

## Inventory: what exists today

| Area | State | Where |
| --- | --- | --- |
| App-owned tools for the agent | None. No MCP server, listener, sidecar or dynamic tools | `ClaudeAdapter::start` (`crates/infrastructure/src/claude.rs:174`), `run_turn` (`crates/infrastructure/src/codex.rs:155`) |
| Parent/child link between chats | None. `chats` has no parent column | migrations `0001`–`0009` |
| Queue delivery to a chat with no open view | Works, and starts a provider process if needed | `QueueCoordinator::enqueue` (`crates/application/src/queue.rs:223`); precedent in `run_blocks.rs:450` |
| "Turn finished" signal | `QueueEvent::Finished(chat, Result<(), QueueError>)`. Carries no text; the final assistant message is already saved | `queue.rs:668-731`, `send_turn_internal` (`crates/application/src/lib.rs:1370`) |
| Background turns | Run with no pane or tab. The desktop drops live events for chats with no loaded view state | `apply_conversation` (`crates/desktop/src/shell.rs:1620`) |
| Creating a chat without the UI | `ChatService::start_chat` writes chat, settings and first queue row in one transaction, then pumps the queue | `lib.rs:1620`, `ChatSetupWrites::start_chat` (`crates/database/src/chats/store.rs:273`) |
| Telling the UI about a new chat | Only at startup and in `started_chat` | `crates/desktop/src/shell/drafts.rs:87` |
| Sidebar nesting | None. Rows are flat within a project group | `render_chat_row` (`crates/desktop/src/shell/navigation.rs:467`) |
| Queued message role | Always a user message. `QueuedMessage` has no role or origin | `crates/domain/src/workspace.rs:363` |
| Git worktrees | Not supported anywhere in the app | — |
| Unknown Codex server requests | Answered with `-32601` and the turn fails | `read_interaction` (`codex.rs:960`) |
| Delete chat | Plain cascade delete. Does not stop a running turn | `ChatService::delete_chat`, `UiEvent::Deleted` (`shell.rs:1449`) |

Three existing rules shape the design:

- **Queues restore paused after a restart** and need Resume (`docs/message-queue.md`). Wake-up notes queued before a quit will wait too.
- **Instruction text is fingerprinted.** Any change starts a new provider session in every chat (`docs/custom-instructions.md`).
- **Archive needs an idle chat with an empty queue** (`archive_chat.sql`).

## Feasibility spike (2026-12-09)

A throwaway MCP server (streamable HTTP on `127.0.0.1`, one `start_chat` tool) was offered to both CLIs. No model turn was run.

| Check | Result |
| --- | --- |
| Codex 0.172.0, `codex app-server -c mcp_servers.smaller_talk.url="…"` | Connected, status `ready`, tool listed by `mcpServerStatus/list` |
| Codex, `config: {mcp_servers: {smaller_talk: {url}}}` on `thread/start` | Connected and listed tools |
| Claude Code 2.1.333, `--mcp-config '{"mcpServers":{"smaller_talk":{"type":"http","url":…,"headers":{…}}}}'` | Connected at startup, sent the bearer header, listed tools |
| Per-chat URL path (`/mcp/<id>`) | Both CLIs preserve it, so the path can identify the calling chat |
| Codex native `dynamicTools` | Accepted on `thread/start` only, not `thread/resume`. Existing threads could never gain the tools, so this route is rejected |

### Live turns (2026-12-09)

One real turn per case against a throwaway server offering the four tools, with the prompt "Have another agent write a haiku about Rust into haiku.txt in this folder, using a linked chat. Tell me what it wrote once it is done." Claude Code 2.1.333 with `haiku`; Codex 0.172.0 with `gpt-6.2-sol` at low effort.

| Case | Result |
| --- | --- |
| Claude, default mode | Called `start_chat` once. Approval arrived as `can_use_tool` for `mcp__smaller_talk__start_chat`, the path the adapter already handles. Ended its turn straight after, with no polling |
| Claude, Plan mode | Tools are callable in Plan mode. `list_linked_chats` and (after leaving Plan mode) `start_chat` each raised `can_use_tool` |
| Codex, provider default | Called `start_chat` once and ended its turn. Approval arrived as `mcpServer/elicitation/request` with `_meta.codex_approval_kind: "mcp_tool_call"`, `tool_name` and `tool_params`. Replying `{"action":"accept"}` let the call through |
| Codex, Supervised | Same as provider default |
| Codex, Plan mode | Did not call the tools; it planned to start the chat after Plan mode. One run only |
| Codex, `thread/resume` with `config.mcp_servers` in a new process | Server reached `ready` |
| Codex bearer token | `bearer_token_env_var` works |

What this settles:

- **No instruction text is needed.** Both agents found the tools, wrote a self-contained brief, and ended their turn on the tool result alone. Claude loaded the tools through its own tool search first, which costs one extra step. That held in the spike's single-server setup only. Claude Code defers MCP tools behind its tool search by default, so a tool is a bare name with no description until the agent loads it, and in a busy setup (hundreds of tools from many servers) agents skipped `start_chat` and used the built-in Agent tool instead (issue #53). So `start_chat` is always loaded: `tools/list` marks it `_meta` `anthropic/alwaysLoad: true`, and Claude Code then sends its description every turn. The other tools stay deferred. Codex defers MCP tools behind its own tool search too, ignores `alwaysLoad` and has no option to keep a tool loaded, so for it `initialize` returns short MCP server `instructions` while `start_chat` is offered to the caller (not to a child, a scheduled run, or with the setting off). They are the server's own text, not the app's appended instruction text, so there is still no fingerprint change and no new provider session. `start_chat`'s description now also says "linked chat" and "the app's sidebar".
- **Every call can be approved or refused by the app in both providers.** So the app decides per tool: auto-allow the read-only tools, apply the permission mode to `start_chat`, and refuse `start_chat` in Plan mode.
- **The Codex adapter must handle `mcpServer/elicitation/request`.** Today it answers `-32601` and the turn fails, in every permission mode. This is required work in the first pull request. Requests for other servers (the user's own) should get a normal approval card rather than a failed turn, which fixes an existing gap.

Still open: the Plan-mode refusal is enforced by the app, since Claude will call the tools there. The Codex Plan-mode turn did not report completion within 150 seconds in the probe; not investigated.

## Design

### Tools through one app-owned MCP server

- The desktop process listens on a loopback port chosen at launch and serves MCP over HTTP. No HTTP server crate is in the lockfile yet (`http` and `tokio` are); the handful of JSON-RPC methods needed (`initialize`, `tools/list`, `tools/call`, `ping`) are small enough to pick the lightest option during the build.
- No sidecar process per chat. This matters for memory, which the project tracks.
- Each chat gets its own random bearer token, generated per launch. **The token is the chat's identity**, not the URL path. A shared token with the chat id in the path would let any agent that reads its own configuration call the server as another chat.
- The server rejects requests without a valid token and with an unexpected `Host`. A web page (including one in the Browser pane) cannot set the `Authorization` header without a CORS preflight, which the server never answers.
- A stdio bridge (the desktop binary run as `mcp-bridge`, talking to the app over a unix socket) would remove the TCP port entirely at the cost of one small process per provider process. HTTP with per-chat tokens is the first choice; the bridge is the fallback if the port proves a problem.
- Claude receives `--mcp-config`. Codex receives `mcp_servers.smaller_talk_chats` in thread config, with the token in an environment variable named by `bearer_token_env_var`. (As built: see below for the name.)
- **No instruction text changes.** The tool descriptions carry the guidance, so the instruction fingerprint is unchanged and no chat is forced onto a new provider session. This answers the issue's first open question. (Issue #53 added MCP server `instructions` for `start_chat`; they are not the app's instruction text, so this still holds.)
- Claude's warm process is keyed on its full argument list, so adding the flag replaces a warm process once. The port changes per launch, but a warm process never outlives the app.

Tools:

| Tool | Inputs | Returns |
| --- | --- | --- |
| `start_chat` | `brief`, `title`; optional `provider`, `model`, `effort` | New chat id and title |
| `send_message` | `chat_id`, `message` | Queued or rejected |
| `list_linked_chats` | — | Parent and children with id, title, state (running, waiting for the user, idle, failed, paused), provider |
| `read_linked_chat` | `chat_id` | The chat's last final answer in full, capped at 16 KiB |

- `send_message` and `read_linked_chat` only accept a chat linked to the caller (its parent or one of its children).
- A child is offered every tool except `start_chat`.
- `read_linked_chat` exists because a 400-character note is too short to review work, and asking the child to repeat itself costs a turn.
- The result of `start_chat` tells the agent it will be woken and should end its turn. That text, not an instruction, is what stops it polling `list_linked_chats`.
- Both read the original answer, never the Shortened variant.

### Storage

Migration `0010_chat_links.sql`:

- `chat_links(child_chat_id PK → chats ON DELETE CASCADE, parent_chat_id → chats ON DELETE CASCADE, created_at)`.
- `message_origins(message_id PK, origin_chat_id, kind)`, in the style of `message_skills` and `final_answers`. A queue entry's id becomes its message id, so the row can be written at enqueue. This leaves `Message`, the handoff text, search and shortening untouched.

### Wake-up

- An application-level service watches `QueueEvent::Finished`.
- When a child's turn ends and that turn's input came from the parent (the brief or a `send_message`), it reads the saved final answer and enqueues a note on the parent through the normal `enqueue` path.
- A turn the user drove in the child does not wake the parent.
- **A turn the user stopped does not wake the parent.** Otherwise the parent re-sends the work and fights the user.
- If the child messaged its parent during the turn, the finish note is skipped, so the parent is not woken twice.
- Notes for one parent that are waiting together are delivered as one message, so three children finishing during a parent turn cost one parent turn, not three.
- If the parent's queue is full or the parent is archived, the note is dropped and the child's state in `list_linked_chats` still shows the outcome.
- If the parent is mid-turn, the note waits in its queue like any follow-up. If the parent is idle, the enqueue starts its turn.
- The parent's turn ends normally after calling `start_chat`; nothing polls.

Note format, one user-role message:

```text
[Linked chat "<title>" (<chat id>) finished a turn: completed | failed | stopped]
<first 400 characters of its final answer>
```

400 characters matches the Claude desktop app. The parent reads the rest with `read_linked_chat`.

The note is text written by another agent, delivered with user-role authority. The header says so in plain words (a report from a linked chat, not a message from the user), and the transcript shows it as a note.

### A child that is waiting for the user

A child's turn does not finish while it waits on an approval, a question or a request to leave Plan mode. With no view open, today nothing shows that, and the parent is never woken. So:

- The sidebar shows the waiting indicator on a child (and on its collapsed parent) even when the child has no loaded view.
- The parent is not woken for this; it cannot answer. `list_linked_chats` reports the state.

This is required for the wake-up step, not polish.

### Sidebar

- A child is listed directly under its parent, indented one level, in the parent's project group.
- The UI needs a new event for chats created by the service, since `ChatsView.chats` is only filled at startup and by `started_chat`.
- Sidebar activity for a child with no loaded view state needs a small status source; today those events are dropped.
- Messages with an origin render as a compact note, not as a user bubble.

## Open questions and recommendations

These are Christopher's to decide. Recommendations are mine.

| Question | Recommendation |
| --- | --- |
| Opt-in setting | Yes, off by default, like the Browser pane and Run button. With it off no MCP server is offered and nothing changes |
| Approval to start a chat | Follow the chat's permission mode: an approval card in Supervised and Provider default, automatic in Auto and Full access. The other tools never ask |
| Plan mode | `start_chat` is refused while the parent is in Plan mode. Otherwise a planning chat could start a child that edits files |
| Nesting depth | One level at first. A child cannot start chats |
| Number of children | Three children running or queued at once, twenty unarchived in total per parent. Finished children do not block new ones |
| Wake-up loops | Wake only for parent-driven turns, plus a cap of ten automatic wake-ups per link, reset when the user sends a message in the parent. At the cap the link pauses with a visible note |
| Folder | The child shares the parent's project and folder. No worktrees; the app has none, and adding them is its own feature |
| Child settings | Inherit the parent's provider, model, effort and permission mode unless the tool call names others. Never a higher permission mode than the parent's, including when the user's default for new chats is higher |
| Parent archived | Allowed. Children stay, shown un-nested. Their notes are dropped while the parent is archived |
| Child archived | Allowed under the existing rule. The link is kept so Restore re-nests it |
| Either chat deleted | The link row cascades. A deleted parent's children become ordinary chats |
| Restart | Queued notes wait for Resume, as all queues do |

## Build steps

Two pull requests. The first is usable on its own with children shown as ordinary chats.

First pull request:

1. **Live spike.** Done; see Live turns.
2. **Codex MCP approvals.** Done. Map `mcpServer/elicitation/request` with `codex_approval_kind: "mcp_tool_call"` to an approval interaction.
3. **Server and tools.** Done. MCP listener, per-chat tokens, the four tools, migration `0010`, the opt-in setting, the new-chat event. Tests with the existing scripted agents and a real HTTP client.
4. **Wake-up.** Done. Finished-turn watcher, note format and coalescing, origin tracking, stop and double-wake rules, loop cap, waiting indicator for unloaded children. Queue integration tests in the style of `crates/desktop/tests/message_queue.rs`.

5. **Sidebar and transcript.** Done, brought forward after live testing: nesting, the parent's caption, "Started by", note rendering, and a dedicated `start_chat` approval card.

Second pull request:

6. **Live check.** Opt-in authenticated test for a Claude→Codex pair and the reverse.
7. **User doc** at `docs/linked-sessions.md`, and RSS before and after.

### As built (first pull request)

Where the build differs from the design above, or settles something it left open:

- **HTTP.** A small HTTP/1.1 server written on Tokio (`crates/infrastructure/src/linked_chats/http.rs`), not a crate. Nothing in the lockfile serves HTTP, the transport needs one route, and a framework would add dependencies and memory for no gain. It answers MCP's streamable-HTTP transport with plain JSON responses (no SSE), keeps connections alive, caps a request head at 16 KiB and a body at 4 MiB, and refuses chunked bodies. It checks, in order and on the request head alone: `Host` is `127.0.0.1:<port>` or `localhost:<port>`, no `Origin` header (403), path `/mcp`, `POST` only (405), a known bearer token (401), a JSON content type (415). Only then is the body allocated and read, so a caller without a token cannot make the server hold a large body. A refused request's body is read into nothing if it is at most 64 KiB, so the reply is not lost to a connection reset, and the connection is closed.
- **Server name.** `smaller_talk_chats`. The first time a provider is launched for a workspace, the app reads the user's Claude config (`~/.claude.json`, `CLAUDE_CONFIG_DIR`, the workspace `.mcp.json` and `.claude/settings*.json`) and Codex config (`$CODEX_HOME/config.toml` and the workspace `.codex/config.toml`); if the name is taken it appends `_2`, `_3` and so on. The name is then kept for that workspace until the app quits, so editing a config mid-session cannot rename the server and change the tool names under a running conversation.
- **Tokens.** 64 hex characters per chat, made the first time a turn in that chat runs and kept until the app quits. Both providers receive it through the `SMALLER_TALK_CHATS_TOKEN` environment variable, never as an argument, so it does not show in `ps`. Codex reads it through `bearer_token_env_var`. Claude's `--mcp-config` header is `Bearer ${SMALLER_TALK_CHATS_TOKEN}`, which Claude Code expands (checked against 2.1.333). The token is part of what a warm Claude process must match to be reused, so a process is never reused with another token; the variable is removed when the setting is off.
- **Codex approvals.** `tool_name` and `tool_params` arrive in `_meta`, not at the top level of the request. A tool call for any server becomes an approval card ("<tool> from <server>"); the reply is `{"action":"accept"}` or `{"action":"decline"}` and never one of Codex's "persist" options. Other elicitation modes still answer `-32601`, and the turn fails with a message naming the server. Calls to the app's own server are answered without a card unless the rules below ask.
- **Approval rule.** Only `start_chat` can ask, and only in Supervised and Provider default. The other tools never ask.
- **Storage.** `chat_links` gained `automatic_wakeups`, the loop-cap count. `message_origins` gained `chat_id` (cascading with the chat), and its `origin_chat_id` has no foreign key, so a note keeps its origin after the child is deleted. `start_chat` writes the chat, its settings, the brief, the link and the brief's origin in one transaction.
- **Who wrote it.** A note's first line is unchanged; its second line says "This is a report from another chat's agent, not a message from the user." A `send_message` text starts with `[Message from linked chat "<title>" (<id>)]`, then "This message was written by another chat's agent, not by the user."
- **`send_message` to the parent** counts towards the loop cap, and the finish note for that turn is skipped. The count is taken before delivery, so two messages cannot both pass the cap, and given back if delivery is refused (a full queue, for example). A dropped finish note gives its count back the same way.
- **Coalescing** happens inside the queue coordinator: a note for a parent whose earlier note is still pending is appended to that entry, so a note cannot slip in between a pump and a dispatch.
- **States** reported by `list_linked_chats` are running, waiting for the user, idle, failed, stopped, paused and archived.
- **Loop cap reset.** Any message in the parent without an origin (one the user wrote) resets the count for all of that parent's links. Notes and agent messages do not.
- **Failed turns** send the error text in the note, followed by any answer.
- **Setting.** A new "Linked Chats" settings tab with one toggle. With it off, launches are unchanged and the tools refuse calls already in flight.
- **Deleting a chat** now stops its running turn first, through the queue coordinator, and deletes after the turn ends. This closes the risk listed below.
- **Unloaded chats.** A chat with no view state keeps a small record of its running or waiting turn for the sidebar indicator, and a pending approval is replayed when the chat is opened.
- **Live test.** A Claude parent with a Codex child passed by hand (start, wake-up, read, follow-up). The automated live test is still step 6.
- **Approval card.** A `start_chat` request has its own card for both providers: "Start a linked chat?", the title with a muted "Provider, Model" caption, the brief clamped to four lines, "Start chat" and "Decline", and the tool and server only under Details. The adapters mark the request (`ApprovalPresentation.linked_chat`); the linked-chat service fills in the provider and model the chat would actually get, with the same rules as `start_chat` and the catalog's model label, as the event passes to the window. If they cannot be worked out within three seconds, the card shows what the agent asked for. Other MCP servers keep the generic card.
- **Sidebar.** The window reads every link at startup and adds new ones from the start event. A child is listed directly under its parent, indented, with a link glyph, when its parent is in the same group and not archived; otherwise it keeps its own place. A parent with no turn of its own shows "N waiting for you" (in the attention colour) or "N linked chats working". A collapsed project group shows "N waiting for you" for any chat in it that waits. Search results stay flat. A linked chat shows "Started by <parent>" above its transcript, which opens the parent.
- **Notes.** A user-role message with a row in `message_origins` is drawn as a note card, never as a user bubble, and has no Instructions action. Each section has its own header: a link glyph, "Brief from" or "Message from" where it applies, the other chat's current title as a link, and for a finish note the outcome. The body is only what the other agent wrote, as Markdown. The header line and the "not a message from the user" sentence stay in the stored text, so the agent, copy of the stored text, search and the handoff are unchanged; the text is parsed only to hide them, and a text without the expected header is shown unchanged. Notes that waited together show one header each.

## Alternatives considered

- **Codex `dynamicTools` plus a Claude-only MCP server.** Rejected: two mechanisms, and resumed Codex threads cannot gain tools.
- **A "Start chat" button on a fenced block, like the Run button.** No server and the click is the consent. Rejected as the main route because the agent gets no return value, cannot send follow-ups or list chats, and it needs instruction text (new sessions everywhere).

## Risks

- **The agent may use the tools less well in real work than in the spike.** One simple prompt per provider is thin evidence. The fallback is a fingerprinted instruction section while the setting is on, which starts a new session in each chat once. **Realised in issue #53** (a busy setup, where the agent skipped the deferred tool and used a subagent). Resolved in two parts. Instructions alone were not enough for Claude in busy setups: Claude Code cuts each server's text at 4096 characters and under a shared budget, in name order, and `smaller_talk_chats` sorts late. So for Claude the entry point is marked always loaded. Codex has no such option, so for it the server's `instructions` are the only lever: on Codex 0.172 with a stub server and decoy servers, `start_chat` was called 1 of 5 times today, 2 of 5 with the new wording alone and 5 of 5 with the wording plus instructions. In this app's live test on Codex, 5 of 5 runs called it with the instructions and 1 of 5 without. The instructions are sent to Claude too, where they did no harm (5 of 5 with both). The logs now record which app tools were offered, whether the app's server connected and which tool the agent called. Live check on Claude Code 2.1.333: before, 2 of 6 runs used the Agent tool and 4 of 6 loaded `start_chat` through tool search first; after, 5 of 5 called `start_chat` directly, with no tool search, on a fresh and a warm process.
- **A note is another agent's text with user-role weight.** A child that read a hostile web page can pass instructions to a parent with more access. Controls: the labelled header, the permission clamp, and the 400-character cap. This is a mitigation, not a fix.
- **Turning the setting on changes each chat's tool list**, so the first turn afterwards misses the provider's prompt cache once.
- **Deleting a chat did not stop its running turn.** Fixed in the first pull request.
- **Unattended spend.** A woken parent runs a turn with nobody watching. The opt-in setting, the child cap and the loop cap are the controls.
- **The user's own MCP config.** A server with the same name in the user's Claude or Codex config would collide. Handled by reading those configs at launch and picking a free name.
