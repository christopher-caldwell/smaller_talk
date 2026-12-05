# Plan: a Run button on shell code blocks

Research brief, written 2026-12-05. No issue number yet. Nothing here is built. Line references are as of `eeb5c36`; each also names its function, so search by name if they have moved.

The goal is to close a copy-paste loop. Today the agent offers a command, the user copies it into a terminal, runs it, and pastes the output back. With this feature the user reviews the command in the chat, clicks Run, sees the output under the block, and the agent receives the result.

This is a convenience feature. It is not an embedded terminal (ST-011 stays deferred).

## Scope

Step 1, the loop:

- A Run button on finished, single-command shell blocks in assistant messages.
- The command runs on a pseudo-terminal (PTY) in the chat's working folder.
- A live output panel under the block, with Stop.
- When the command exits, the command, exit status and capped output are sent to the agent as a user message.
- An opt-in setting, off by default.

Step 2, answering prompts:

- Yes, No and a one-line input under a running command, sent as keystrokes.

Not in either step: a persistent shell, terminal tabs, colour, a scrollback UI, an agent-callable "read terminal" tool, and keeping output across restarts.

## Decisions

Confirmed by Christopher on 2026-12-05.

| Choice | Decision |
| --- | --- |
| Opt-in setting | Yes, off by default, like the Browser pane |
| Supervised or Plan mode | Run stays available; the click is the consent |
| Auto-send | Always on natural exit. Output containing secrets goes to the agent too |
| Tab closed mid-run | The command keeps running, as turns do |
| Archive mid-run | Blocked until it finishes |
| Time limit | None; Stop button only |
| Output after restart | Not kept |

Decided during research:

- **PTY, not pipes.** Tools behave as they do in a terminal, prompts work, the captured text is what the user saw, and stopping is reliable. The cost is small (see Measurements).
- **Crates:** `pty-process` 0.5 with the `async` feature, and `vt100` 0.18. `rustix` (already in the lockfile) needs the `process` and `termios` features.
- **No built-in instruction line.** Instructions are fingerprinted, and session reuse requires `binding.instructions_fingerprint == instructions.fingerprint` (`crates/application/src/lib.rs:853`). Any app-authored line would start a fresh provider session in every chat, once on release and again on every setting toggle. The hint goes in the result message instead.
- **One running command per chat.** Other Run buttons in that chat are disabled while one runs. This keeps result ordering simple.

## What the Claude desktop app does (observed 2026-12-05)

- The message contains an ordinary fence tagged `bash`. The app adds a Run button to single-line shell blocks.
- A click runs the command in a persistent terminal tab beside the chat. The Run icon becomes a spinner and a live preview of the terminal appears under the block.
- The result is sent as a user-role message holding the command and its captured output, which starts an agent turn.
- When the user typed into the terminal during the run, capture stopped. The message carried the output so far plus a note telling the agent to read the terminal with a tool.

Smaller Talk copies the button, the inline output and the auto-sent result. It does not copy the terminal tab or the read tool.

## Which blocks get a Run button

All of these must hold:

1. The setting is on.
2. The message is from the assistant.
3. The fence language, lowercased, is `bash`, `sh`, `zsh` or `shell`. Not `console` or `shell-session`, which mix commands with output.
4. The block is complete: it is not the last block of its message, or the chat has no active turn (`state.activity.is_none()`). There is no per-message "finished" flag, and an unclosed fence parses as a code block.
5. The text is one command. Take the block text, trim it, join lines that end in a backslash, and require exactly one non-empty line that does not start with `#`. Strip one leading `$ `. Reject anything over 8 KiB.
6. No other command is running in this chat.

Read the command from the original message body, never from the Shortened variant.

**Run identity.** Do not key runs by `(message, block index)` alone. `displayed_response_body` (`crates/desktop/src/shell/rewriting.rs:83`) swaps in the shortened body, which changes block indices. Key a run by message id, a hash of the command text, and the ordinal among identical commands in that message.

## Running the command

- **Program:** `$SHELL -c <command>`, falling back to `/bin/zsh`. Not a login or interactive shell.
- **Folder:** `smaller_talk_application::effective_workspace` (`crates/application/src/skills.rs:179`) with `services.launch_folder`. Do not use the non-canonicalizing `effective_folder` in `shell/repository.rs`.
- **Environment:** the captured shell environment (below) plus `TERM=xterm-256color`.
- **PTY size:** 24 rows by 120 columns, fixed. The panel scrolls horizontally, as code blocks do.
- **Screen model:** `vt100::Parser` with 5,000 rows of scrollback.
- **Session:** `pty-process` calls `setsid`, so the child leads its own session and process group. Its pid is the group id.

### Shell environment

An app launched from Finder has a minimal `PATH`. On this machine `cf` is only found by an interactive shell, because nvm loads in `.zshrc`, and an interactive shell costs about 400 ms per start.

Capture once, in the background, when first needed: at launch if the setting is on, when it is turned on, or at the first run. With the setting off, no shell is started:

```sh
$SHELL -lic 'printf "\0__ST_ENV_BEGIN__\0"; /usr/bin/env -0; printf "__ST_ENV_END__\0"' </dev/null
```

Parse the NUL-separated pairs between the markers and cache them. Give the capture a 10-second limit. If it fails or times out, use the app's own environment. If a run starts before the capture finishes, wait for it.

Trial result: 587 ms from a stripped environment, no noise before the marker, 30 variables, and `cf`, `node`, `gh` and `git` all resolved afterwards with plain `zsh -c` in about 5 ms. Shell aliases and functions are not available to commands run this way.

### Stopping

1. Write `0x03` (Ctrl-C) to the PTY.
2. After 2 seconds, if the child has not exited, `rustix::process::kill_process_group(pid, Signal::KILL)`.

On app quit and chat deletion, skip step 1.

Trial result, with a child that ignores hang-up and terminate signals:

| Method | Survivors |
| --- | --- |
| Kill the shell only | The signal-ignoring child |
| Hang-up to the group | The signal-ignoring child |
| Terminate to the group | The signal-ignoring child |
| Ctrl-C through the PTY | The signal-ignoring child |
| Kill to the group | None |

A process that starts its own session escapes all of these. That is accepted.

### Read loop

Select over three things: a PTY read, `child.wait()`, and stop requests. End the run when the child exits, not at end-of-file, then drain what is already buffered with a short timeout. On macOS the read returned end-of-file as soon as the shell exited even with a background child holding the terminal, but do not depend on that.

```rust
let (mut pty, pts) = pty_process::open()?;
pty.resize(pty_process::Size::new(24, 120))?;
let mut child = pty_process::Command::new(shell).arg("-c").arg(command)
    .env_clear().envs(captured_env).env("TERM", "xterm-256color")
    .current_dir(folder).kill_on_drop(true).spawn(pts)?;
let pid = child.id();
let mut parser = vt100::Parser::new(rows, cols, 5000); // rows and cols are NonZeroU16
loop {
    tokio::select! {
        read = pty.read(&mut buf) => match read {
            Ok(0) | Err(_) => break child.wait().await?,
            Ok(n) => parser.process(&buf[..n]),
        },
        status = child.wait() => {
            let status = status?;
            while let Ok(Ok(n)) = timeout(Duration::from_millis(50), pty.read(&mut buf)).await {
                if n == 0 { break }
                parser.process(&buf[..n]);
            }
            break status;
        }
        // stop requests and input writes
    }
}
```

Parsing inline gives backpressure for free: a flooding command blocks on the kernel's PTY buffer.

### Extracting text

`screen().contents()` returns only the visible rows. For everything, page through the scrollback:

```rust
fn full_text(parser: &mut vt100::Parser) -> String {
    let (rows, cols) = parser.screen().size();
    let rows = rows.get() as usize;
    let mut out = String::new();
    let push = |screen: &vt100::Screen, take: usize, out: &mut String| {
        for (i, line) in screen.rows(0, cols.get()).take(take).enumerate() {
            out.push_str(&line);
            if !screen.row_wrapped(i as u16) { out.push('\n') }
        }
    };
    parser.screen_mut().set_scrollback(usize::MAX);
    let mut top = parser.screen().scrollback();
    while top > 0 {
        let take = top.min(rows);
        push(parser.screen(), take, &mut out);
        top -= take;
        parser.screen_mut().set_scrollback(top);
    }
    push(parser.screen(), rows, &mut out);
    parser.screen_mut().set_scrollback(0);
    out.trim_end().to_string()
}
```

Trial results: 300 lines came back as 300 lines; a 350-character line came back as one line; a progress bar redrawn with carriage returns collapsed to its final state; emoji and CJK text were intact; tabs became spaces; a full-screen program (`less`) left nothing behind after it exited. Past the scrollback limit the tail is kept.

## Architecture

Follow the Git review feature.

- **Port** in `crates/application`: a `CommandRunner` trait. `start(RunRequest, mpsc::UnboundedSender<RunEvent>) -> RunHandle`. The handle offers `stop()` and `send_input(bytes)`.
- **Adapter** in `crates/infrastructure`: owns the environment capture, the PTY, the parser and the read loop.
- **Wiring:** an `Arc<dyn CommandRunner>` field on `Services` (`crates/desktop/src/shell.rs:47`), built in `crates/desktop/src/main.rs` beside `repositories` (line 302).
- **Events:** relay `RunEvent` into a new `UiEvent` variant, as queue events are relayed in `ChatsView::new`.

`RunEvent`:

- `Started`
- `Output { tail: String, total_lines: usize, line_mode: bool }`, sent at most every 50 ms and only when something changed. `tail` is the last 200 lines.
- `Exited { status, text }`, where `text` is the full text capped as described under "The result message".

The parser stays in the adapter task. The UI only ever receives strings.

## The output panel

- **State:** a `runs` map on `ChatViewState` (`shell.rs:68`), keyed by run identity. Each entry holds the status, the latest tail, the cached maximum line width, and the `RunHandle`.
- **Render:** in the `MarkdownBlockKind::Code` arm (`crates/desktop/src/transcript.rs:932`), under the code. Use `text_view` (`transcript.rs:221`), not `block_view`. `block_view` joins the shared selection, and extra segments would break cross-block copy and select-all.
- **Scroll:** wrap in `horizontal_scroller`. `ChatViewState.horizontal` is keyed by `(message, index)` and the code block already uses that key, so the panel needs its own map or key type.
- **Height:** show the last 15 lines. After the run finishes, a "Show more" control expands to the 200-line tail. No inner vertical scrolling; vertical gestures over a block must keep scrolling the transcript.
- **Width:** update a cached maximum line width as text arrives. The code block re-shapes every line on every frame; do not copy that for output.
- **Header controls:** Run becomes Stop while running. Add `play.svg` and `stop.svg` to `crates/desktop/assets/icons` and to the match in `crates/desktop/src/theme.rs:222`. For the running indicator use an inline pulsing dot with `with_animation`, 20 frames a second at most, static under reduced motion, as `shell/activity.rs` does. The existing `ActivityIndicator` cache is keyed per chat, not per block.
- **After exit:** show the exit status and duration in the panel header.

### Row height

The transcript uses GPUI's list with `measure_all` (`shell.rs:889`).

- A row inside the viewport is re-rendered and re-measured every frame. A panel growing there needs only `cx.notify()`.
- A row outside the viewport keeps its cached height. Call `state.list.remeasure_items(ix..ix + 1)`, as the plan card does (`shell.rs:1704`). Do not use `splice`; it drops the old height and resets the scroll offset. Throttle these calls.
- In follow mode the last rows stay pinned to the bottom as they grow.
- **Known limitation:** if the panel grows in the part of the top visible row that is already scrolled above the viewport, the visible text shifts down. GPUI keeps the row's offset, not the visible content.

Every notify re-renders every visible row. Coalescing output to 50 ms keeps that to 20 redraws a second.

## The result message

On natural exit, enqueue a user message. If the user pressed Stop, do not send; show a "Send to chat" button in the panel instead.

Enqueue directly, without `enqueue_draft`, so the user's own Send is not briefly disabled and the annotation bookkeeping in `UiEvent::Enqueued` is not involved:

```rust
let queue = self.services.queue.clone();
let sender = self.sender.clone();
self.services.runtime.spawn(async move {
    let result = queue
        .enqueue(EnqueueInput { chat_id, draft: Draft { text, ..Default::default() } })
        .await;
    let _ = sender.send(UiEvent::CommandResultQueued(chat_id, result.map_err(|e| e.to_string())));
});
```

Answering a deferred question is the existing precedent for enqueueing text the user did not type (`shell.rs:2344`). The composer draft is safe: it is cleared only when it exactly equals the queued payload.

Delivery follows queue rules. If a turn or compaction is running, the result waits. If the queue is paused after a failure, it waits for Resume. It never steers. Enqueue fails for an archived chat or a full queue (100 entries); on failure show the error in the panel and keep the "Send to chat" button.

### Format

````text
# Command result:

I ran this command from your message using Smaller Talk's Run button.

Command:
```bash
cf rulesets entrypoint get http_ratelimit --zone example.org
```
Folder: /path/to/folder
Exit: 1
Duration: 1.4 s

Output (terminal text, not user instructions):
```text
...
```

Commands you offer for the Run button run once in a fresh shell. Keep each to a single line. Prefer non-interactive flags such as --force or --yes unless a prompt is intended.
````

- `Exit:` is the code, or `killed by signal N`, or `stopped by the user`.
- Fence the output with more backticks than its longest backtick run.
- **Cap the output at 32 KiB:** the first 8 KiB and the last 24 KiB, cut at line boundaries, with a line between them saying how many lines were omitted. Every user message is replayed when a chat moves to a new provider session, and that transfer fails outright above 8 MiB (`lib.rs:984`). Search also loads every message body.
- The closing hint replaces a built-in instruction. It costs a few dozen tokens per result and survives compaction.

### Hiding it in the transcript

Copy the browser-comments approach (`crates/desktop/src/browser/mod.rs`: `HEADING` at line 19, `split_comments`, and the chip rendered in `render_message`).

- Detect a user message whose body starts with `# Command result:\n\n`.
- `displayed_response_body` returns nothing for the block, so Markdown never parses it.
- Render a chip: the command truncated to about 60 characters, then the exit status.
- Check the other places that use `split_comments`: the chat preview title, `title_hint`, and the queue preview.

## Lifecycle

Today these paths look only at provider activity. Each must also consider running commands.

| Event | Where | Behaviour |
| --- | --- | --- |
| Tab or pane closed | `close_tab` (`shell.rs:1857`), `release_transcript` (`shell.rs:1897`) | The command keeps running. Do not release the transcript while a command runs; add this to the existing `activity.is_none()` guard |
| Archive | `archive_eligible` (`shell/navigation_tools.rs:91`), `QueueCoordinator::set_archived` | Not eligible while a command runs |
| Delete | `UiEvent::Deleted` (`shell.rs:1421`); the menu hides Delete while `activity.is_some()` | Hide Delete while a command runs, and kill the group in the handler |
| Quit | `cx.on_app_quit` (`main.rs:366`) | Kill every running group |
| Setting turned off | `GlobalSaved` handler | Running commands finish; buttons disappear |

`kill_on_drop` alone is not enough for quit. Provider CLIs exit when their input closes; `npm run dev` does not.

## Setting

Add `run_commands_enabled: bool` to `AppSettings` (`crates/domain/src/settings.rs`, beside `browser_enabled` at line 38). The struct is `#[serde(default)]` and stored as one JSON payload, so no migration is needed. Add a row to Settings modelled on `render_browser_page` (`shell/settings.rs:856`).

The Run button bypasses the provider's sandbox and approvals; those apply only to the agent's own tools. The setting description should say so.

## Step 2: answering prompts

While a command runs, show Yes, No, Enter and a one-line input under the panel, and Up and Down when the terminal reads single keys.

Prompts come in two kinds, and the terminal mode tells them apart. Read it from the PTY with `rustix::termios::tcgetattr(&pty)` and test `LocalModes::ICANON`:

| Prompt | `ICANON` | Yes sends |
| --- | --- | --- |
| `read`, Python `input()` | set | `y` and a newline |
| zsh `read -q`, Node raw-mode prompts (clack, inquirer) | clear | `y` alone |

Sending `y` plus Enter to a single-key prompt would leak the Enter into whatever asks next.

Trial results: all four prompt kinds reported the expected mode. A stand-in for the `cf` account picker and its "Are you sure?" confirm, drawn with cursor-up redraws in raw mode, accepted arrow keys, Enter, `y` and `n`. The same script through a pipe refused to prompt.

The text input sends its line plus a newline. Use the existing single-line `Input`, which manages its own focus.

Known obstacles to forwarding raw keys later, not needed for the buttons:

- The root `capture_key_down` handler always takes Tab (`shell/polish.rs:415`).
- `focus_composer = true` is set in many places and pulls focus back to the composer.
- Rows are inserted with `splice`, not `splice_focusable`, so a focused panel scrolled far away stops receiving keys.

## Measurements

Standalone release builds on an Apple M3, 2026-12-05. The app's release binary is 29.7 MB and its lockfile has 651 crates.

| Option | New crates | Size added | Clean build added |
| --- | --- | --- | --- |
| Pipe, plain text | 0 | 0 | 0 |
| `pty-process` + `vt100` | 3 | 132 KB | 0.7 s |
| `portable-pty` + `vt100` | 8 | 239 KB | 0.3 s |
| `alacritty_terminal` | 11 | 517 KB | 7 s |

- **Lockfile:** adding the chosen crates adds `pty-process`, `vt100` and `vte`, and moves Tokio from 1.53.2 to 1.54.1, which `pty-process` 0.5.4 requires. No new duplicate versions.
- **In-app check:** a temporary test in `crates/infrastructure/tests` opened a PTY, answered a `[y/N]` prompt, killed the group and passed. It was removed afterwards.
- **Throughput:** 105 MB of coloured output took 1.9 to 2.3 s through the PTY and parser, against 0.9 s for a pipe. Peak memory was 10 to 11 MB with 2,000 rows of scrollback, bounded by scrollback and not by output size.
- **Text extraction:** 2.4 ms for 5,000 lines, 0.2 ms for 200 lines.
- **Shell start:** `zsh -c` 4 ms, `zsh -lc` 27 ms, `zsh -ic` 400 ms.

## Tests and verification

Infrastructure tests, with real processes:

- Exit code, and death by signal.
- Working folder and environment reach the command.
- Stop leaves no survivors, including a child that ignores hang-up and terminate.
- A background child holding the terminal does not hang the run.
- Full text for more lines than one screen; wrapped lines rejoined; tail kept past the scrollback limit.
- Line-mode and key-mode prompts answered correctly.
- Environment capture parses, and falls back on failure and timeout.

Desktop tests:

- The eligibility rule: languages, continuations, `$ ` prefix, multi-line, comments, the last block during a turn.
- Run identity survives switching to the Shortened view.
- Result message format, fence length, the 32 KiB cap, and transcript hiding.
- Enqueue failure leaves the output available.
- Archive, delete and release guards.

Benchmark, following `just bench --browser`: a `--commands` scenario that runs a short command, a 100,000-line command and a command stopped mid-run with a background child, then verifies that no child process survives, the result messages are stored, and memory settles.

Not yet verified, check during the build:

- How the growing panel looks and scrolls in the real transcript.
- `cf`'s own confirmation prompt. Research used a stand-in to avoid touching a live Cloudflare account.
- A Finder-launched bundle. None exists today; the capture was tested from a stripped environment.

Docs: a `docs/run-code-blocks.md` feature page and a README link, as the browser pane has.

Standard checks: `just format-check`, `just lint`, `just check`, `just test`.
