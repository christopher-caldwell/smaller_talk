# Mobile access feasibility review

[Issue #92](https://github.com/christopher-caldwell/smaller_talk/issues/92) was
researched and rechecked against the same tree, `3a29c91` (0.8.0). Keep the
single Mac host, independent navigation, and read-only milestone before writes.
**Phase 0 remains open.** First prove trusted HTTPS on a physical iPhone with
synthetic data. A pair code cannot authenticate the page that asks for it.

## Findings that change the plan

Four temporary probes exercised the existing application with synthetic values,
the queue test suite's temporary SQLite database and scripted provider, and the
approval module's test harness. They reproduced the following behavior. These
are local API calls. There is no mobile endpoint in this build.

| Reproduction | Observed in 0.8.0 | Required before exposing the action |
| --- | --- | --- |
| Fail a turn, wait for pause, resume, then stop using the original entry ID. | The retry stops. A queue entry survives across attempts. | Assign a fresh attempt ID on each dispatch. Compare it inside the coordinator for stop and blocking answers. Test delayed actions against a retry of the **same** entry. |
| Save a draft, enqueue identical content, then answer a blocking request with a stale ID. | Enqueue clears the draft. The stale answer never reaches the provider, but the queue pauses. | Make draft transfer explicit. Return stale/conflict to the caller outside the queue failure path. A losing client must leave the winner's turn and queue alone. |
| Create an app offer, detach the turn, then approve its ID under another chat. | The callback runs. The offer map stores only the callback by ID. | Store the owning chat alongside the callback. Check ownership and take it under the same lock, including for denial. Test that a wrong-chat answer leaves the owner's offer usable exactly once. |
| Give a synthetic secret question to both answer formatters. | `answered_questions` redacts it. `answer_message` returns the original value. | Refuse secret questions before constructing deferred text on either client. Never enqueue the value. This probe does not establish that a live provider sends secret deferred questions. |

Two further conclusions follow from [the coordinator](../crates/application/src/queue.rs)
and [startup recovery](../crates/database/src/queue/sql/recover.sql).

- **A duplicate start must never replay resume.** Resume resets failed entries
  to pending and clears the pause. Startup pauses every restored queue and
  [marks interrupted deliveries uncertain](../crates/database/src/queue/sql/recover_delivery.sql).
  Return the original receipt plus current status on replay, including after
  restart. Only a fresh creation initiates delivery. If the host dies between
  commit and dispatch, preserve manual recovery.
- **A queue snapshot is a preview.** It truncates text to 160 characters,
  filters a delivered entry and clears `active_entry` as soon as stop is
  requested. Track stopping until completion. Neither this preview nor
  `Started(chat)` identifies a unique execution attempt.

## What to reuse

The numbers below refer to the code findings in #92.

| Findings | Verified boundary and adjustment |
| --- | --- |
| 1–3, 5–6 | [Desktop startup](../crates/desktop/src/main.rs) wires one coordinator, router, runtime and store. The actor serializes commands and runs different chats concurrently. [ChatService](../crates/application/src/lib.rs) accepts a caller-supplied chat ID and generates a first entry ID. [SQLite](../crates/database/src/chats/store.rs) commits the chat, preferences and entry together. The desktop separately requests delivery. Existing-chat [enqueue](../crates/application/src/queue/enqueue.rs) uses a [writer reservation](../crates/database/src/transaction.rs), archive check, 100-entry limit and [draft transfer](../crates/database/src/queue/mod.rs). These are two distinct transaction paths. |
| 4, 11, 19 | [WorkspaceService](../crates/application/src/workspace.rs) validates project membership on preference saves and invalidates native sessions on provider, project and permission transitions. First send bypasses that method. [Desktop defaults](../crates/desktop/src/shell/settings.rs) can fall back to an enabled provider without a model. [Visibility](../crates/domain/src/settings.rs) checks enabled and hidden flags, not catalog membership. Move readiness, current model and effort validation to phase 4, before the first mobile send. Keep the picker in phase 6. Reuse [ProviderControl](../crates/application/src/settings.rs) and [AgentRouter](../crates/infrastructure/src/catalog.rs). |
| 7–10 | [BackgroundTurn and apply_conversation](../crates/desktop/src/shell.rs) retain activity and a blocking request for unopened chats. Partial text and ordinary deferred questions need view state. App offers have a separate deque. [watch_queue](../crates/application/src/queue/watch.rs) enriches approvals and gives linked chats another output path. Observe its final output, [linked starts](../crates/application/src/links.rs), [schedule starts and retention deletes](../crates/application/src/schedules.rs), and successful desktop writes. Independent channels have no common commit order. Requery changed entities and discard stale reads after deletion. |
| 12–14 | Keep [new-chat recovery](../crates/desktop/src/shell/drafts.rs) desktop-only. The normal composer clears on the local `UiEvent::Enqueued` result. No production assignment of `Some` to `ChatViewState.submitted` was found. The similarly named session field is separate. A remote `UserMessage` clearing the composer is unproven. The [matching draft deletion](../crates/database/src/queue/sql/clear_draft.sql) is proven. Test equal text, edits in flight and simultaneous sends independently. |
| 15–18 | [AppApprovals](../crates/application/src/approvals.rs) handles both turn-bound questions and offers surviving a turn. Its boolean identifies app-owned IDs, not successful resolution. [Interaction](../crates/domain/src/workspace.rs) formats answers but does not enforce allowed choices. [Codex](../crates/infrastructure/src/codex.rs) parses async questions and [Claude](../crates/infrastructure/src/claude.rs) shares the question parser. Preserve distinct blocking, deferred and app-owned lifetimes. |
| 20 | Keep [loopback MCP](../crates/infrastructure/src/linked_chats/http.rs), [panels](local-panel.md) and [chat extensions](chat-extension.md) isolated. MCP rejects browser Origin headers. Extension requests have a separate event channel and acknowledgement protocol. Keep them desktop-only. |

## Revised delivery order

### 0. Prove the connection before committing to a stack

Use an isolated test page on one selected LAN interface. Try a stable hostname
with a matching, already trusted certificate first. Verify name resolution,
firewall behavior, Wi-Fi isolation, sleep/wake, address changes and certificate
renewal. If testing a private CA, transfer trust independently of the page,
verify identity on the Mac and document removal. [Apple requires explicit trust
for manually installed roots](https://support.apple.com/en-us/102390).
Do not accept a certificate warning or fall back to plaintext.

Compare a small embedded HTML/CSS/JavaScript fixture with a locked TypeScript
build using the same two screens. Measure clean build, embedded bytes and
signed app size. The lockfile includes rustls but lacks Axum, Hyper and
tokio-rustls. Measure the server dependency change separately. Keep runtime
assets inside the Mac app. No stack or certificate workflow is approved yet.

### 1. Prove two clients without a network

Keep the projection in Application and compose it at desktop startup. Preserve
the existing lifecycle workers. Give each host launch a new epoch. In one
serialized step capture active state, revision and a bounded subscription.
Read durable history afterward. Merge by message ID, giving persisted final
messages precedence over partials. Apply later revisions once in order.
Append deltas, replace snapshots, and retire partials on persistence or failure.
A new epoch, missing revision or overflow requires a fresh snapshot. Bound
buffered bytes as well as event counts and never wait on a slow client.

Test a commit during history load, a replacement snapshot, two subscribers at
different speeds, a background request, a post-turn offer and deletion during
load. A restart restores durable history and queues. In-memory callbacks cannot
be recovered from SQLite.

### 2–3. Pair, then ship a read-only monitor

Keep the listener off by default. Serve one origin with a short-lived,
single-use challenge, rate limiting, explicit Mac confirmation and a revocable
per-device Secure, HttpOnly, SameSite cookie. Validate Host, protect mutations
against [CSRF](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html)
and [deny framing](https://cheatsheetseries.owasp.org/cheatsheets/Clickjacking_Defense_Cheat_Sheet.html).
Revoke open streams as well as future requests. Expose only the public pairing
shell before authorization. Use explicit response fields and safe error codes.
Keep raw provider errors, paths, credentials and internal bindings out of DTOs.

Try one [EventSource](https://html.spec.whatwg.org/multipage/server-sent-events.html)
per client. Treat Last-Event-ID as a cursor hint. Require resnapshot after a gap
or host restart. Add bounded history reads before testing long conversations.
The [existing query](../crates/database/src/chats/sql/list_messages.sql) returns
every row. Page using its stable pair of creation time and ID. Exercise Safari
lock/unlock, revoked sessions and malicious transcript content before writes.

### 4–6. Submit, answer, then configure

1. Bind a device and operation ID to the action, target and original payload.
   Persist the receipt inside each existing write transaction. Check for replay
   before capacity or changed defaults, after authorization. Reject conflicting
   reuse. Retain receipts beyond queue removal and test lost responses after
   completion and restart. Keep native delivery uncertainty visible.
2. Desktop currently removes the card before confirmation and queues
   `LeavePlanMode` and `Respond` separately. A failed settings write does
   not prevent the next command. Validate and claim answers in one shared
   workflow. Distinguish accepted from resolved. Keep deferred questions
   available until enqueue succeeds.
   For Leave Plan, claim first, use the narrow mode update, report write or
   forwarding failures and reconcile before retry. Denial leaves mode alone.
   Keep forms, open links and secrets out of generic approval controls.
3. Serialize preference changes with dispatch and compaction. Reject stale
   revisions. Preserve binding metadata and dispatch-time resolution. Display
   effective permissions read-only. Keep global configuration on the Mac.

### 7. Verify the packaged app

Follow [release checks](releases.md) with temporary data. Test both directions
of the phone/Mac handoff on the installed build, including disconnect, restart
and paused recovery. Compare disabled, idle, streaming and reconnect costs
against a fresh baseline. [The default benchmark](memory-benchmark.md) includes
a real Codex request. Historical results on other revisions cannot establish
this baseline.

## Evidence and limits

On the clean 0.8.0 baseline, `just format-check`, `just lint`, `just check` and
`just test` passed (602 passed, 11 opt-in tests ignored). The first test run
exhausted the shell's 256 file descriptors. The successful rerun used a soft
limit of 4096 for that shell. The four temporary probes above were removed
after verification and are excluded from those counts.

Start with [message_queue](../crates/application/tests/message_queue.rs)
(the issue places it under desktop), [new_chat](../crates/application/tests/new_chat.rs),
[linked_chats](../crates/application/tests/linked_chats.rs),
[scheduled_tasks](../crates/application/tests/scheduled_tasks.rs) and
[agent_protocols](../crates/infrastructure/tests/agent_protocols.rs).
[Live provider tests](../crates/desktop/tests/live_providers.rs), physical
Safari, LAN/TLS, performance measurements and installed DMG checks remain
unverified. No listener, production data access or runtime changes were added.
