# Chat workspace

## Local data

The default data folder is `~/Library/Application Support/SmallerTalk/`. Before upgrading, quit all copies of Smaller Talk and back up this folder, including `chats.sqlite3` and attachments. If you use a [custom data directory](development.md#run-locally), back up that folder instead.

If you enabled Mobile Access, the `mobile` subfolder includes private signing keys and paired devices. Encrypt your backup and [review pairings before restoring](mobile-development.md#git-and-backups).

## Use

Use the [model picker](settings-git-response-display.md#settings-and-models) to choose a provider and model for each chat. The effort menu shows the selected model’s available choices, current selection, and default when known. Use Up/Down or Home/End to navigate, Enter to choose, and Escape to return to the composer.

Tab/Shift+Tab reaches existing buttons and inputs; Enter/Space activates buttons, with visible focus borders. Tooltips explain provider, mode, attachment, tab, and navigation controls. Search has a clear button; Escape clears search and returns to the composer. Chats with an empty or “Untitled” saved title display a first-message preview without changing their stored title.

Buttons, tabs, sidebar chat rows, the composer field and transcript messages declare roles and labels through GPUI's AccessKit adapter (messages read as "You: …" or "Assistant: …"). Approval and question buttons, Stop, settings (sections, toggles, pickers), menus and pickers are labelled too; the browser pane is not, and the resulting macOS tree has not been inspected or tried with VoiceOver.

- Selecting a sidebar chat opens or focuses its tab. Closing a tab keeps the chat and draft. Tabs, the active tab, drafts, selections, reading positions, and sidebar state survive restart.
- New Chat, Cmd+T, or Cmd+N opens one reusable unsent draft. The conversation enters saved history only when its first message or attachment is sent; whitespace alone does not create a chat. The draft, selected settings, and attachments survive switching tabs or restarting. Closing its tab retains the draft for the next New Chat action. Cmd+W closes the current tab; Ctrl+Tab and Ctrl+Shift+Tab switch tabs. Cmd+B toggles the sidebar and Cmd+F focuses search. The sidebar folds when resizing into a compact window. Expanding it at narrow widths overlays navigation rather than shrinking the conversation; selecting a chat closes the overlay.
- Use the + beside a project, its New chat menu item, or Start a chat in an empty project to open a draft assigned to that project. The draft appears under the project immediately; its first send saves the chat with that project and working folder. These actions reuse the unsent draft and preserve its text and attachments. Project menus also rename or remove projects. Chat menus assign or unassign chats. A project can have an optional local working folder; removing it keeps its chats. Chats without a project folder use the launch directory. When Finder launches the app from `/`, they use `Workspace` in the data folder.
- Search matches literal text in titles, messages, and project names, including Unicode lowercase matching. It returns at most 50 chats with excerpts. Selecting a message result reveals that message. Matching runs in the database adapter over streamed rows, keeping complete histories out of the search UI.
- Chat/Plan selects native provider behavior. Questions and approve/deny requests appear inline. A request to leave Plan mode requires an explicit choice.
- Drag files onto the composer or use its attachment button. PNG, JPEG, GIF, and WebP images become native visual input. Other files become saved paths the agent can inspect using its own tools. Attachment-only messages work.
- See [sending and queuing messages](message-queue.md) for composer shortcuts and steering.
- Responses support tables, lists, task lists, emphasis, strikethrough, quotes, links, and highlighted code. Select text and use Cmd+C, or use a response/code Copy button.
- Add [skills](skills-design-options.md) to individual messages or set [custom instructions](custom-instructions.md) for a project or all chats.

## Composer and scrolling

The composer uses three, five, or seven visible draft rows according to window height, with a stable two-row toolbar in narrow panes. Attachment chips stay in one horizontally scrollable strip. Long drafts support wheel scrolling with a small position indicator; edits and caret navigation reveal the caret again. Single-line fields scroll horizontally instead of wrapping. Conversation widths come from measured pane layout and retain reading position through resizing. Vertical gestures over tables/code continue scrolling the transcript; focused wide blocks support Left/Right and Home/End for horizontal navigation.

At short window heights, an inline pending request temporarily takes input priority while the unsent draft stays saved. Each new request starts with its own scroll position, so approval headings remain visible after scrolling a preceding question.

## Context and storage

Switching provider or effective working folder creates a fresh native session containing the saved visible conversation and attachment references. Subsequent turns resume that session. Hidden reasoning and provider-specific tool state are not transferred. Failed retries reuse the persisted user message; partial responses remain saved. Oversized or missing context fails visibly rather than being silently omitted.

Smaller Talk keeps the most recently used Claude process available for up to two idle minutes so the next turn can use its existing MCP connections. A change to the working folder, instructions, model, effort, permissions, or attachment directories starts a new process. Processes older than 15 minutes are restarted on the next turn so Claude can reload workspace instructions, skills, and the installed CLI. Compaction stops the warm process before opening the same underlying session.

A new Claude process for a turn waits for its MCP servers before it takes the message; Claude caps that wait, and the status reads **Connecting tools…** meanwhile (about a second). Without the wait, a new chat's first message sees no connector tools at all, so Claude cannot use them for it. In a resumed session, a server that is still connecting at Claude's first request is announced to the model as gone and then announced again in full once it connects. Those notices stay in the conversation and are read again by every later request: measured at 5,400 tokens for one restart with 231 connector tools, and more with more connectors (issue #51). The `process_initialized` diagnostic event records each startup's duration, and each `frame` event for a Claude request records `context_tokens`, the API's own count of what the request sent, so a log shows exactly what a restart added.

A Claude process whose background work is still running, such as a command started with `run_in_background` or a monitor, is not stopped after the two idle minutes or replaced by another chat's process, since the work would stop with it; it is also not restarted at 15 minutes while that work runs or Claude's reply to it waits to be shown. Changing the chat's startup settings or compacting it still restarts the process; a process with background work is asked to stop (SIGTERM), so Claude stops those commands too instead of leaving them running, then killed after two seconds if it has not exited. Quitting the app asks every Claude process to stop the same way, and so does stopping a turn or a turn that fails: killed outright, Claude leaves the command it is running going, and closing its input does not end it. When background work ends, Claude starts a reply by itself. Smaller Talk queues an entry for it in the chat, shown as **Background task finished**, and the turn for that entry shows Claude's reply instead of sending anything. When several background tasks end together, Claude starts one turn for each and all but one end at once with nothing to say; those are skipped, so one entry shows the reply. If the process is gone by then, the entry shows without a reply. After a restart of the app, a waiting entry is sent to Claude as a request to report the task's outcome.

Codex works the same way. The most recently used Codex app-server stays available for up to two idle minutes, and the chat's next turn goes straight to it: no new process, no wait for connectors, and requests the prompt cache serves almost whole. Measured with codex-cli 0.172.0, a warm turn took about 1.2 seconds against about 4 for a new process. A change to the working folder, instructions, model, permissions, or linked-chat connection starts a new process, as do 15 minutes since the process started, another chat's turn, and compaction, which closes the warm process before opening the thread. Effort and Plan mode travel with each turn and keep the process.

A command Codex leaves running when its turn ends, such as a dev server it was asked to start, runs until it exits or its Codex process ends. Codex reports it as a command item that started and has not completed. While one runs, the process is not closed after two idle minutes, not restarted at 15 minutes, and not replaced by another chat's turn. Changing the chat's startup settings or compacting it still restarts the process, which stops the command. Smaller Talk ends a Codex process by closing its input, so Codex stops the commands it started before it exits, and kills it only if it has not exited five seconds later. Killed outright, Codex leaves a running command going with nothing to stop it. Stopping a turn ends its process this way, as does a turn that fails, and quitting the app asks every Codex process to stop (SIGTERM).

A new Codex process waits for its thread's MCP servers to report that they have started before it sends the message, capped at 15 seconds; the status reads **Connecting tools…** meanwhile. Codex would hold the turn for them anyway, but it lists the skills of connector-backed plugins (Google Drive, Notion and the like) only once its connectors are ready, and a turn started sooner leaves them out. It also appends the whole skills list to the thread again whenever the list changes: on one thread, each switch between the two lists added 1,300 to 4,500 tokens. Waiting gives every turn, warm or new, the same full list. A thread from before this change gets it once, on its next turn. Each Codex `frame` event for `thread/tokenUsage/updated` records `context_tokens` and `cached_tokens` for the latest request, and `process_initialized` records startup time and how many MCP servers reported.

Claude's model list comes from turn startup when available. Initial discovery and an explicit provider refresh can start a separate process. Regular sends reuse the last catalog, including after five idle minutes.

Attachments are copied into app-managed storage; source files remain untouched. A message accepts at most 100 files, 10 MiB per image, 80 MiB total images, and 50 MiB per other file. Transferred image context counts toward the same limits. Provider limits still apply. Thumbnails have bounded dimensions and decoding allocation; their GPU caches belong to mounted thumbnail elements. Unreferenced app-owned files are collected at startup.

SQLite stores projects, settings, drafts, attachment references, turn settings/status, and restored UI state. Startup marks incomplete turns as interrupted. Transcript rows use GPUI’s variable-height list, with cached measurements and bounded Markdown/text-view caches. Closing an inactive tab clears its heavy view caches; closing a responding tab keeps its execution alive and clears those caches when it finishes.

## Inline visualizations

Image and visualization references show their title, caption or a short label. The app does not fetch or execute content from these references.
A reference quoted in code is left as written.

## Lines written for another app

A browser activity notice shows its title without the provider’s markup. Code examples, quoted notices and messages you typed stay as written. A queued message from another chat is shown as its sender and what that agent wrote, without the lines meant for the receiving agent. These are display changes only: storage and what agents receive are unchanged.

On a paired phone, saved replies and queued messages are cleaned the same way. Text still streaming, the parts of a long reply loaded with **Show more**, and delivered linked-chat messages are shown as stored.

## Split panes

Use the pane button above the conversation to split right or down, even out the layout, switch focus, or close a pane. Splits can be nested in either direction. Drag a divider to resize; double-click it to restore equal sizes. Each conversation keeps its own measured transcript width, reading position, composer, draft, model, and permissions.

An empty pane offers open conversations that are not already visible. Opening a conversation that another pane already shows focuses that pane. Closing a pane keeps its conversation open as a tab and does not stop its execution. The pane tree, divider ratios, visible conversations, and focused pane are saved locally with the existing session state and restored on restart.

| Shortcut | Action |
| --- | --- |
| Cmd+D | Split right |
| Cmd+Shift+D | Split down |
| Cmd+Option+] / Cmd+Option+[ | Focus next / previous pane |
| Cmd+Option+W | Close focused pane |

## Conversation permissions

The composer has a permission menu beside the model and effort controls. It identifies the selected provider and applies to that conversation. Each provider's choice is remembered separately, including after an application restart. Settings → Providers & Models also offers a permission default for each provider; those defaults apply to new conversations.

| Choice | Behavior |
| --- | --- |
| Provider default | Use the provider's native configuration. Existing conversations without a saved choice use this option. |
| Supervised | Request approval for commands and file changes. |
| Auto-accept edits | Allow file edits while other actions can require approval. |
| Auto | Use the provider's automatic action review. |
| Full access | Allow commands and edits without routine approvals. |

The adapters enforce these choices through native permission controls. Codex receives explicit approval, reviewer, and sandbox policies on thread start/resume and on each turn; Claude receives its permission-mode flag. Returning from an explicit mode to Provider default starts a [fresh native session](#context-and-storage) so a resumed Codex thread cannot retain its earlier elevated policy. [OpenCode](opencode.md#what-differs) offers a smaller set. Native account, organization, and explicit ask/deny policies still apply. Unsupported controls surface provider errors; when Claude reports a different effective mode, the composer shows the requested and effective selections.

Chat/Plan remains a separate control. Permission changes are locked while an operation is running, and the selected choice is saved before another message can be sent. Response shortening keeps its separate isolated configuration.

## Project navigation and local archive

The controls beside **New chat** sort and filter projects. **Alphabetical** is the default. **Last chat updated** uses the latest saved user or assistant message in each project's unarchived chats; projects without messages sort last. Drafts and streaming tokens do not change the order. Chat ordering within a project stays the same.

**Filter projects** opens Project visibility, with search, individual switches, Show all, and Hide all. Hidden projects also disappear from sidebar search. The reset control beside the active filter shows all projects without changing the sort or collapse choices. Open tabs, panes, drafts, and execution continue normally. Newly created projects are visible, and the unassigned Chats group stays visible. Clicking a project's title or disclosure arrow collapses its children. Sorting, visibility, and collapse choices survive restart.

**Archive chat** is available in a saved chat's action menu once the chat is idle and its queue is empty. It saves a local archive timestamp and closes that chat's tabs and panes after the write succeeds. History, draft content, attachments, settings, and the native provider binding are retained. The app makes no provider archive or delete request. Existing Delete chat behavior remains separate.

The archive icon at the bottom of the sidebar, or in its collapsed rail, opens **Archived chats**. This view searches archived titles, project names, and saved messages across all projects, including hidden projects. Selecting a chat opens its transcript read-only. Restore returns it to ordinary chat navigation and opens it for continuation, preserving project filter and collapse choices. Startup removes stale archived chat references from saved tabs and panes.

## Commands and activity

Type `/` at the beginning of the Mac composer to open the command picker. Arrows navigate, Enter accepts the suggestion, and Escape dismisses the picker. Submit the command to run it. Use `$name` for skills. Commands such as `/usage` and `/compact` take no arguments or attachments. The composer keeps the draft when it rejects a command. Paths containing additional slashes, escaped commands, and commands inside prose or code remain ordinary text.

Submit `/usage` on your Mac or phone to see usage for the selected provider, including in a draft chat. Gemini reads Antigravity quota balances. Codex reads ChatGPT account limits. OpenCode shows seven days of local token and cost statistics. Claude Code runs its built-in `/usage` when the installed CLI advertises it in headless mode. Older CLI versions may only offer the command in the terminal. In that case the Mac shows the last usage reported during a turn when available. Smaller Talk shows the result beside the composer and keeps it out of chat history. If a phone draft has no model choice, the query uses the Mac’s default enabled provider, or the first enabled provider if no default is set.

Compaction requires an idle, unarchived conversation with an empty queue and a binding valid for its current provider, folder, and custom instructions. Send a normal message first if the current configuration needs a new session. Codex resumes the thread and calls `thread/compact/start`; Claude resumes the session and sends its native `/compact` command. Native completion is required before reporting success. Claude can report that there is not enough history to compact. Compaction preserves the local transcript and binding and does not append a local user or assistant message.

Compaction runs through the same per-chat coordinator as delivery. Follow-up messages entered during compaction wait in the durable queue. A compaction failure holds them for review; there is no automatic command retry or text-prompt fallback. Startup has the existing 25-second deadline, followed by a 180-second compaction deadline. A timeout reports an uncertain outcome.

Starting, Connecting tools, Working, Thinking, Responding, and Compacting display a small green pulse beside the status in the conversation and sidebar. Waiting for input remains a static attention indicator. The pulse uses a separate view, runs at most 20 frames per second, and respects reduced motion. Enabled send and queue controls use the activity green on hover and keyboard focus; disabled controls retain their muted appearance.

## Verification

The opt-in compaction smoke test uses disposable workspaces, local databases, and native sessions:

```sh
SMALLER_TALK_LIVE=1 cargo test -p smaller-talk-desktop --test compaction native_compaction_preserves -- --ignored --nocapture
```

It compacts both providers, verifies that local messages and bindings are unchanged, and asks each provider to recall a synthetic token on the next turn. This passed with Codex CLI 0.163.0 (`gpt-6-luna`) and Claude Code 2.1.303 (`claude-haiku-5-5`). Deterministic tests cover archive retention/failures, search filtering before its result limit, preference reopening, native compaction acceptance versus completion, unsupported/disconnected providers, timeout cleanup, and queue serialization.

Native UI verification used a disposable application, database, and deterministic Codex fixture. It covered wide and 480-logical-pixel windows, split panes, sorting, individual/bulk project visibility, filtered search, collapse and restart restoration, local archive/read-only viewing/restore, command selection versus execution, unsupported-command draft retention, compaction/working feedback, and green send/queue hover states. GPUI tests verify that the pulse stops after any outstanding frame when waiting or when reduced motion is enabled, and that stale archived tabs/panes are cleared on restoration. The ordinary application database was not migrated or changed by these checks.
