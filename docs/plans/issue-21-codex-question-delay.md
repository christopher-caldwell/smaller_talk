# Plan: Codex questions leave the chat "Working…" for several seconds (#21)

Issue: https://github.com/christopher-caldwell/smaller_talk/issues/21. Codex (GPT-6.2-Sol, Chat mode) ends a reply with a question and bullet options. The chat then stays on "Working…" for several seconds, no question card appears, and eventually the turn resolves.

## What the measurement showed

The first version of this plan blamed the adapter's own waits: the 2 s idle grace, the 5 s `thread/turns/list` check and the 5 s wait for the app-server to exit. Running the real Codex (0.172) through a timing harness in Chat and Plan modes ruled that out. None of those waits fired: `turn/completed` arrived about 40 ms after the last item, and the process exited 40–80 ms after stdin closed.

The delay comes from Codex itself:

1. **Chat mode asks asynchronously.** In `default` collaboration mode, Codex does not call `request_user_input`. It completes an `agentMessage` item with `phase: "final_answer"`, `delivery: "async"`, an id like `call_…`, and a `questions` array (`[{ title, options: [string] }]`). Its `text` is the question followed by the options as a bullet list, which is what the screenshot shows.
2. **Codex then runs one more model round.** Because the question does not wait for a reply, Codex keeps the turn open and asks the model to continue. The model returns an empty `final_answer` message, and only then does `turn/completed` arrive. That round took 1.3–1.5 s in a small test workspace and several seconds in a long chat, because the whole context is sent again.
3. **The adapter ignored the question.** It only treated `item/tool/requestUserInput` as a question, so Chat mode showed prose and "Working…" until the extra round finished. The empty closing message could also replace the question as the turn's final answer.

Plan mode is unaffected. There, Codex calls `item/tool/requestUserInput`, the turn waits for the reply, and the existing card appears straight away.

## Fix: show the card as soon as the question arrives

The extra model round is Codex's behaviour and the app cannot skip it. Instead, the question no longer waits for it.

- **Domain.** `Interaction` gains `deferred: bool`: the provider asked without waiting, so the answer is sent as the user's next message rather than as a response to the provider. `Interaction::answer_message` turns the card's answers into that message (one question gives the chosen values; several give each prompt followed by its answer). It returns nothing until every question has an answer.
- **Codex adapter** (`crates/infrastructure/src/codex.rs`).
  - When an `agentMessage` with `delivery: "async"` and questions completes, send `ExecutionEvent::Interaction` with `deferred: true`, using the item id as the interaction id.
  - An empty `final_answer` no longer replaces the final text, and empty text items are skipped when joining the transcript, so the question remains the reply.
  - `parse_questions` accepts `title` as the question's id and prompt when `id` and `question` are missing.
- **Queue** (`crates/application/src/queue.rs`). A deferred interaction does not mark the run as waiting and does not become `pending_request`, so steering and dispatch carry on as normal.
- **Desktop.**
  - The card appears immediately with "Send answer" and "Dismiss", plus the hint "Your answer is sent as your next message." The chat shows "Waiting for you" (`crates/desktop/src/interactions.rs`).
  - "Send answer" enqueues the answer through the same path as the composer (`ready_to_send` and `enqueue_draft`, split out of `send`). If Codex is still finishing, the message waits in the queue, or can be steered in.
  - The card survives `Finished` for its turn. It closes when the user answers or dismisses it, sends their own message, or a new user message appears in the chat (`dismiss_deferred` in `crates/desktop/src/shell.rs`).
  - The steer button treats only non-deferred requests as blocking (`shell/composer_panel.rs`).

Known limit: the chat keeps one pending card. If Codex sends a blocking request (an approval, say) while a deferred question is open, the blocking request replaces it.

The adapter waits described in the first version of this plan are left as they are. They did not contribute to this delay.

## Tests

- `agent_protocols.rs`: `codex_offers_an_async_question_without_waiting_for_the_turn_to_end`. The fixture emits commentary, the async question, a 0.4 s pause, an empty closing `final_answer` and `turn/completed`. The card must arrive before the turn finishes, marked deferred, with the right id, prompt and options. The turn must complete without any response from the app, with no trailing empty text and no second card, and the final answer text must be the question.
- `message_queue.rs`: `deferred_question_leaves_steering_open`. Steering still reaches the provider after a deferred question.
- `crates/domain/src/workspace.rs` (unit test): `deferred_answers_become_the_next_message_once_complete`.
- Run the [lint and test checks](../development.md#checks).
- Manual: in Chat mode, ask Codex to "ask me which of two options I prefer". The card should appear with the question, and answering it should send the choice as the next message.

## Files

`crates/domain/src/workspace.rs`, `crates/infrastructure/src/codex.rs`, `crates/infrastructure/src/claude.rs`, `crates/application/src/queue.rs`, `crates/desktop/src/shell.rs`, `crates/desktop/src/shell/composer_panel.rs`, `crates/desktop/src/interactions.rs`, and the tests above.
