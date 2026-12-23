# Mobile access feasibility review

[Issue #92](https://github.com/christopher-caldwell/smaller_talk/issues/92) was
researched and rechecked against the same tree, `3a29c91` (0.8.0). Keep the
single Mac host, independent navigation, and read-only milestone before writes.
**Phase 0 remains open.** Test trusted HTTPS on a physical iPhone with
synthetic data alongside a windowless live reader. Defer production networking
until the owner can connect, reconnect and revoke access safely.

## Recommended implementation

**Start with a read-only monitor.** On reconnect, fetch the current state
regardless of how many events the phone missed. Add sends, answers and
settings separately once both devices agree on what is happening.

| Decision | Why this fits | When to reconsider |
| --- | --- | --- |
| One in-process web adapter, composed in desktop | Reuses the queue, provider sessions and database. A second process would need authenticated IPC and another lifecycle. A GPUI bridge loses unopened chats. | A requirement to run after quitting the Mac app. |
| One bounded long poll for the visible screen | The phone needs current state after sleep. A normal JSON response carries changes and errors together. Periodic polling wakes idle clients. An event log adds retention and replay rules. | Compare SSE on the same fixture if request overhead or latency is material. WebSockets add little while commands remain ordinary requests. |
| Embedded HTML, CSS and browser modules | Two screens can ship through the existing Rust build without a frontend toolchain. Use semantic controls, safe text nodes and a tested Markdown implementation with raw HTML and remote resources disabled. | Add a locked build step only for demonstrated rendering, type-checking or packaging needs. |
| Axum with a maintained TLS integration as the first candidate | Fits Tokio and avoids extending the hand-written MCP parser. Keep HTTP types in the adapter. | Compare incremental dependencies, binary size and shutdown behavior against the existing build before adoption. |

## Delivery sequence

Each numbered section is a reviewable change or test. Run the two discovery
probes in parallel. Keep the [source review and reproduced failure cases](#findings-that-change-the-plan)
as the baseline for implementation. No production listener belongs in the
discovery work.

### 0. Test whether this is usable at home

Start with the user's actual constraint, Safari on the same Wi-Fi without
another app or hosted relay. A QR code solves typing, not certificate trust.

- **If trusted DNS and a certificate already exist**, use a dedicated hostname
  resolving locally to the selected Mac interface. [DNS-01](https://letsencrypt.org/docs/challenge-types/)
  can validate a domain without public inbound access. Keep DNS credentials
  and renewal outside Smaller Talk. Do not require everyone to own a domain.
- **For an ordinary home LAN**, test the Mac's existing local hostname and
  a matching certificate from a private test CA. Confirm resolution on the
  phone first. Transfer only the public root over a separate trusted channel,
  verify it on the Mac, follow [Apple's explicit trust step](https://support.apple.com/en-us/102390)
  and remove the test profile afterward. A trusted root can authorize other
  sites. Keep its signing key off the serving path. Test renewal and removal.
  Do not silently install a root or make this the default without accepting
  that trust and maintenance cost.
- **If neither path is acceptable, stop LAN delivery here.** A self-signed
  warning, plaintext pairing page or JavaScript encryption downloaded over
  HTTP leaves the first page unauthenticated. A VPN or native companion
  changes the no-install constraint and needs a separate product decision.

On a physical iPhone, open a synthetic page, pair, lock and unlock, then
change Wi-Fi, sleep and wake the Mac, restart the app and revoke the phone.
Record the actual steps, time, hostname stability and failures. Test a blocked
firewall and isolated guest Wi-Fi. Show which address to retry and when to
return to the Mac. Use a displayed URL first. [Apple distinguishes listening
from Bonjour operations](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy).
Check the packaged app's prompts before adding discovery. Verify that no
other HTTPS service shares the chosen hostname before issuing cookies.

In parallel, record an isolated, playback-only startup, idle and streaming
baseline on the same Mac and revision. Check the benchmark invocation first.
[The default suite](memory-benchmark.md) also runs a live provider job.
Compare dependency tree, clean build, app size, startup, memory and idle
wakeups for disabled, listening and connected builds. Agree on limits from
measurements before claiming negligible cost.

### 1. Prove convergence without GPUI or HTTP

1. **Give each fact one owner.** SQLite owns saved messages, queue rows,
   projects and preferences. The coordinator owns the active attempt and
   stop state. AppApprovals owns callbacks. Application retains current
   activity, partial text, pending cards and recent terminal state. GPUI
   keeps editors, local drafts, scroll and rendering. Preserve the existing
   desktop event path while comparing both readers on the same fixtures.
2. **Observe early enough.** Attach at startup after watch_queue enrichment,
   even while networking is disabled. Otherwise enabling access midway
   misses earlier text. Reuse the active response buffer where practical.
   Keep only active segments, retire them on persistence, and bound temporary
   copies. Report truncation explicitly if a live preview exceeds its limit.
   Evict terminal state after reconciliation. Remove deleted chats and cancel
   their offers. Give deferred items an explicit lifetime independent of a tab.
3. **Notify after commit.** Publish navigation and detail invalidations from
   successful mutations, including background creation, retention, settings
   and archive. Index by chat ID. Never infer deletion from a missing page.
   A delayed load must match the current selection and revision. Preserve
   desktop selection and unsaved edits when applying another client's changes.
4. **Publish current revisions, not queued deltas per phone.** Use a host
   epoch and monotonic revisions for navigation, selected detail and history.
   A [Tokio watch](https://docs.rs/tokio/latest/tokio/sync/watch/index.html)
   signal can coalesce changes. Subscribe before checking the cursor, capture
   the state and revision together, release locks, then read requested history.
   Return that captured revision even if a later update arrives during I/O.
   The next request immediately sees the change. Never hold a database
   connection, watch borrow or state lock while waiting on a client.
5. **Reconcile by identity.** A persisted message wins over a live copy with
   the same ID. A question answer or steering can split one attempt into
   several assistant IDs. A provider failure can persist partial output.
   Refresh the durable tail on completion or storage error, including when
   the final event was lost. On a new epoch or unknown cursor reload current
   state. Discard replies from an older screen or session. If the refreshed
   tail no longer overlaps the loaded history, replace the page and restart
   pagination. Never splice across a gap.

**Gate.** Two readers join a running unopened chat. One stalls across an
assistant replacement, a question, a committed reply and a second turn.
Both converge with no duplicated text, missed waiting state or impact on
execution. Repeat with linked and scheduled chats, deletion during load,
a post-turn offer and a failed history read. Measure bounded memory with
no readers and with a stalled reader. Keep networking disconnected.

### 2. Pair with an empty protected surface

Desktop owns start, bind errors, disable, revocation and shutdown. Off means
no listener or advertisement. Bind only to the chosen LAN address. Restrict
peers to the selected local network, check Host against the configured
origin, and stop on interface loss or network change pending reconfirmation.
Test IPv4 and IPv6 exposure. Never trust forwarding headers from LAN peers.

1. The Mac opens a short pairing window and displays the HTTPS address and
   a separate single-use code. Limit attempts globally and per peer. A valid
   code creates a pending challenge tied to the requesting browser.
2. Show a matching confirmation value on both screens. The Mac owner approves
   that specific browser. Atomically consume the challenge. Reject competing,
   expired and replayed attempts. A device label alone proves nothing.
3. Issue a random, expiring device session in a host-only Secure, HttpOnly,
   SameSite=Strict cookie. Store only its verifier and lifecycle metadata.
   [Cookies cross ports](https://www.rfc-editor.org/rfc/rfc6265.html#section-8.5).
   Require a dedicated trusted hostname or revisit session storage before
   sharing a name with other HTTPS services. Never put credentials in URLs.
4. Check authorization on every protected read, wait and command. Recheck
   before releasing a waiting response and admitting a mutation. Revocation
   wakes waiters, clears the phone view on contact and prevents new actions.
   It cannot erase data already seen. Accepted work continues. Require Mac
   approval to upgrade a read-only pairing to control, including after an
   app update.

Serve one origin. Keep `/api/health`, pairing and the empty shell free of
private data. Send only allowlisted fields. Exclude attachment paths, binding
metadata, provider configuration and raw errors. Conversation text itself
can contain sensitive data. Explain this scope before approving a device.
Keep transcripts in memory on the phone, outside offline caches.
Return no-store API responses. Check exact Origin and a session-bound
[CSRF token](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html)
on authenticated writes. Protect pairing against cross-site requests too.
Deny framing with [CSP](https://cheatsheetseries.owasp.org/cheatsheets/Clickjacking_Defense_Cheat_Sheet.html),
disable cross-origin access and external scripts, and bound connections,
request bytes, wait duration, output and request rates. Avoid logging bodies,
cookies, codes or raw provider errors.

**Gate.** An unpaired browser cannot read even titles. Test invalid Host,
cross-site writes, simultaneous pairing, expiry, revocation during a wait,
disabled access, bind conflicts and quit with clients connected. Verify the
physical trust path before connecting real data.

### 3. Deliver the monitor

| Surface | Contract |
| --- | --- |
| Project and chat list | Saved unarchived chats grouped by project, including unassigned. Return IDs, titles, activity, queue counts and attention indicators. Keep selection local. |
| Chat detail | A bounded transcript page, one live segment, effective status, queue pause reason and safe pending summaries. Show unsupported actions as “Continue on Mac”. Preserve scroll when loading older rows. |
| Live refresh | One foreground request with the last applied revisions and selected chat. Respond on relevant change or timeout. Coalesce bursts, cancel on navigation and resnapshot on foreground or restart. Back off on failure, mark stale content offline and disable actions until reconciled. |

Use keyset pagination on `(created_at, id)` in descending order, scoped to
the authorized chat. Reverse each page for display. The [original migration](../crates/database/migrations/0001_create_chat_history.sql)
already indexes this order. A temporary SQLite 3.49.1 probe read 10,003 rows
with tied timestamps in pages of 37 exactly once while adding a newer row
between pages. The query plan used the existing index. Test the production
SQLx query separately, including large individual messages and deletions.

For streaming, send a suffix only when message ID, replacement generation
and UTF-8 byte offset match. On replacement, mismatch or reconnect send the
current bounded text. Apply a suffix once at the expected offset. A 64 KiB
answer delivered in 256-byte increments would otherwise resend 8,421,376
body bytes as full prefixes. This is arithmetic, not a network benchmark.
Compare latency, bytes, CPU and wakeups with SSE on the same playback before
changing transports. Either transport must recover without replay history.

**Gate.** Use two real HTTP clients, temporary SQLite and scripted providers.
Reject direct reads of archived chats. Test malicious links and Markdown, long
histories, Safari backgrounding, restarting and disconnect during streaming.
No read may resume a queue, answer a question or cancel work.

### 4. Allow text submission and precise stop

- Resolve defaults, allowed model and effort, provider readiness, project,
  workspace and permissions on the host. Accept plain text and existing IDs.
  Reject blank, oversized or unsupported input. Never accept a host path,
  raw preferences, skill selection or arbitrary command invocation.
- Before sending, retain a browser-generated operation ID with the pending
  draft. On timeout show “Checking submission” and look up the receipt.
  Do not issue a fresh ID automatically. Retain edits made after submission.
  Keep drafts in the tab. Before posting, save the ID, target and original
  input in session storage so a reload can reconcile the submission. If
  storage fails, retain the draft and explain the failure before sending.
  Clear the pending copy on confirmation, explicit discard or sign-out.
  If a receipt is absent while a write may still be in flight, retry only
  with the same ID and payload. Never infer rejection from a timeout.
- Within each existing transaction, enforce uniqueness by device and operation
  ID. Bind the action, target and original input using a canonical digest.
  Check authorization first, then replay before mutable defaults and capacity.
  Return the original chat and entry IDs on a match, conflict on different
  input. Retain receipts through queue removal and host restart for the device
  credential's lifetime. After deletion return a tombstone, never recreate.
  Reject expired credentials and never replay pending operations after re-pairing.
- A fresh start commits preferences, chat, first entry and receipt together.
  Notify both clients and ask the coordinator to dispatch if eligible.
  Keep explicit resume separate. Existing sends enter the same FIFO with
  draft transfer disabled for mobile. Return accepted, queued, paused or
  uncertain status independently of provider completion.
- Move allocation of the existing [TurnRecord ID](../crates/application/src/lib.rs)
  to coordinator dispatch for queued turns and pass it through. This also
  identifies preflight before a record exists. Check chat, entry and attempt
  inside the actor. Stop transitions to stopping until completion. A stale
  stop is harmless. Keep scheduler stop semantics separate.

**Gate.** Race two devices for the last queue slot. Lose a response before
and after commit, retry after completion and restart, and crash before
dispatch. Test equal desktop drafts, a newer edit, a deleted target, failed
delivery and a late stop against the same entry's retry. Verify one durable
submission and no automatic recovery of uncertain native delivery.

### 5. Share interaction resolution

Route both clients through one claim operation. Match chat, server-issued card
identity, kind and lifetime. Provider request IDs can recur. Return stale,
already claimed or invalid without pausing execution. A forwarded response
is pending confirmation until the provider resolves it or the turn ends.

| Request | Authoritative action and failure behavior |
| --- | --- |
| Blocking questions and approvals | Check the active attempt and current card. Validate required answers, allowed choices, multiplicity and custom input. Show complete safe action context or require the Mac. Forward once. |
| Deferred provider question | Claim separately from the active attempt. Commit the next message through the submission workflow. Keep the card on failure. Serialize dismissal and ordinary replies against explicit answers. |
| App-owned offer | Check chat ownership and consume once under lock. Run the callback after releasing the lock. Survive turn completion, invalidate on deletion and surface expiration after restart. |
| Leave Plan | Claim before changing mode. On approval use the narrow write. On write failure do not forward. If forwarding fails after commit, reload mode and request state, report the partial result and avoid a blind retry. Denial leaves mode alone. |
| Secret, form, external link or unknown kind | No remote answer fields or generic approval. Never format secrets as deferred text. Keep extension protocols separate. |

**Gate.** Race Mac and phone approvals, deny from the wrong chat, reuse a
provider ID in another turn, expire a request mid-answer and inject each
write or forwarding failure. Verify callback counts, both views and absence
of synthetic secrets in history, queue payloads, responses and diagnostics.

### 6. Add configuration without stale overwrites

Expose only enabled providers, visible catalog models, supported efforts,
Chat/Plan and read-only effective permissions. Use narrow changes with an
expected revision. Serialize with dispatch and compaction. Reject changes
during active execution. Explain that queued entries use dispatch-time
settings. Recheck after desktop configuration changes and preserve session
invalidation, binding and cross-provider history transfer.

**Gate.** Race an edit with enqueue, dispatch and provider disablement. Test
forged settings, a stale catalog and a native binding update during a save.
Verify no mobile path changes permissions, credentials or project folders.

### 7. Release and rollback

Run the [workspace checks](development.md) and [release checks](releases.md).
Use temporary data and opt-in authenticated smoke tests with recorded CLI
versions for both providers. Verify embedded assets in the installed signed
app, including a Mac without Node. Repeat the phase 0 measurements with
parallel chats, stalled readers and repeated reconnects.

On physical Safari, join a desktop turn, answer a real pending request,
send a follow-up, then start a separate chat and continue it on the Mac.
Interrupt Wi-Fi, sleep the Mac and restart with pending delivery. Compare
history and queue state on both devices. Disable access during a turn and
confirm the listener closes while the turn continues. Document setup,
certificate renewal and removal, device revocation, troubleshooting and
desktop-only actions. Keep access off by default.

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
