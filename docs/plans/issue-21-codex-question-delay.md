# Plan: Codex questions leave the chat "Working…" for several seconds (#21)

Issue: https://github.com/christopher-caldwell/smaller_talk/issues/21. Codex (GPT-6.2-Sol, Chat mode) ends a reply with a question and bullet options. The chat then stays on "Working…" for several seconds, no question card appears, and eventually the turn resolves.

## What the code says

The screenshot shows the question as ordinary Markdown with no native question card, so the most likely cause is a **prose question**. In Chat mode the collaboration mode is `default` (`crates/infrastructure/src/codex.rs:291`). In this mode Codex usually asks in text rather than calling `request_user_input`. The existing fixture `codex_reconciles_a_prose_question_and_an_unanswered_native_request` (`crates/infrastructure/tests/agent_protocols.rs:568`) models this case: Codex streams the question and then reports `thread/status/changed: idle` without a matching `turn/completed`.

On that path the adapter only finishes after three waits in a row:

1. **Idle grace (2 s).** On `idle`, the adapter waits `TERMINAL_NOTIFICATION_GRACE` (`codex.rs:22`, `:494-498`) before doing anything.
2. **Status check (up to 5 s).** It then sends `thread/turns/list` and waits up to `TURN_STATUS_TIMEOUT` for the reply (`codex.rs:344-352`).
3. **Process exit (up to 5 s).** After the turn completes, it drops stdin and waits up to 5 s for the app-server process to exit (`codex.rs:629-661`). Only after that does it send `FinalAnswerText` and return, which is when the UI leaves "Working…".

The wait in step 3 also applies to turns that end with a normal `turn/completed`, so every Codex reply probably has a smaller version of this tail delay.

**Second hypothesis.** The model streamed the prose and then called `request_user_input`. The card only appears once the model has finished generating the tool arguments, so the delay would come from the provider. The adapter already shows the card as soon as the request arrives (`codex.rs:393-401`), and the desktop handles it straight away (`crates/desktop/src/shell.rs:1630`).

## Step 1: measure before changing anything

- Add temporary `log::debug!` timestamps in `execute_interactive` for the events below. The desktop crate already uses `log`, so add it as a dependency of `smaller-talk-infrastructure`:
  - the last `agentMessage` delta;
  - `item/completed` for `final_answer`;
  - `thread/status/changed` (`idle` or `active`);
  - `turn/completed`;
  - the `thread/turns/list` request and its reply;
  - `item/started` for any item type other than text or reasoning;
  - any `requestUserInput`;
  - `drop(stdin)`;
  - the child process exiting.
- Reproduce with the real Codex in Chat mode and then in Plan mode. Use a prompt such as "Before changing anything, ask me which of two options I prefer." Record which hypothesis matches and how long each wait takes.
- Check whether this Codex version offers `request_user_input` in `default` mode (it may be behind a feature or config flag). The answer decides step 3.

## Step 2: remove the tail latency (expected main fix)

1. **Report completion before shutting down the process.** Once `turn_completed` is true, send `FinalAnswerText` and return. Move `drop(stdin)` plus `timeout(5s, child.wait())` and `kill` into a detached `tokio::spawn` reaper. A non-zero exit after a completed turn should be logged (`log::warn!`), not turned into a turn error. Check that `kill_on_drop` and the stderr task still behave correctly when the child moves into the task.
2. **Confirm idle sooner.** When `idle` arrives after a `final_answer` item has completed, request `thread/turns/list` immediately instead of waiting the 2 s grace, or cut the grace to about 250 ms. Keep the current rule that `idle` alone never completes a turn. Also keep the late-`turn/completed` race covered: if `turn/completed` arrives while the status request is pending, it should win.
3. **Show what is happening.** After a `final_answer` item completes, change the activity from "Working…" to a finishing state, or clear it. Then the UI does not suggest that more model work is coming.

## Step 3: only if measurement supports it

- **If Codex calls `request_user_input` after the prose:** on `item/started` for that tool item, if the protocol sends one, show an activity such as "Preparing a question…". Check that the prose and the card don't repeat the same question awkwardly.
- **If `request_user_input` can be enabled in `default` mode:** decide with the user whether Chat mode should enable it, so Codex uses the native card instead of a prose question.
- **Queued message (open question).** The screenshot shows a queued message waiting. When a turn ends with a prose question, the queue sends the next message automatically, and that message may not answer the question. Decide whether a question at the end of a reply should hold the queue. This is not part of this issue unless the user wants it here.

## Tests

- In `agent_protocols.rs`:
  - Tighten the prose-question fixture: the turn should resolve in well under 1 s. The current outer timeout is 8 s.
  - Add a fixture whose app-server sleeps 3 s after stdin closes. `FinalAnswerText` and the return should not wait for it, and the process should still be reaped (check that no child remains).
  - Add a race fixture where `idle`, then the status request, then a late `turn/completed` all arrive. The turn should complete once, with the correct status.
- Keep the existing question, approval and interrupted-turn fixtures passing.
- Manual: the repro prompt in Chat and Plan modes with the real Codex. "Working…" should clear within about 1 s of the last text.
- `just lint` and `just test`.

## Files

`crates/infrastructure/src/codex.rs`, `crates/infrastructure/src/approvals.rs` (activity), possibly `crates/desktop/src/shell/activity.rs` (label), and `crates/infrastructure/tests/agent_protocols.rs`.
