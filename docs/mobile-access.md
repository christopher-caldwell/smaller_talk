# Mobile access feasibility review

For current instructions, see [iPhone setup](mobile-setup.md) and [mobile development](mobile-development.md).
This document records [issue #92](https://github.com/christopher-caldwell/smaller_talk/issues/92) and the original review against `3a29c91` (0.8.0). Later phases describe proposals.

## Implementation status (2026-12-23)

The read-only proof of concept is complete. Chrome on an iPhone paired with the synthetic Mac app. The first attempt bypassed a certificate warning. The owner then enabled full trust and continued testing. The trace measures navigation, not the browser’s trust indicator. Confirm a warning-free connection before using personal data.

With the sticky header, 15 returns worked, then 21 taps inside the link reached another element. After separating the header and scroll pane, all 62 return clicks reached the list. Median click-to-list time was 61 ms. No obstruction was recorded. The performance figures below predate the React UI.

- **Automated:** ten service tests against a scripted provider and temporary
  database, plus a settings-page window test.
- **Headless Chrome over the LAN address** (certificate pinned, so not a trust
  test): pairing, paging, streaming, listener off/on, simulated backgrounding,
  exact final text, question card and revocation passed. Longest gaps between
  received updates were 104 ms and 204 ms in two runs.
- **Release build, offline playback, three-round medians:** disabled and
  listening matched the base build at 63 MiB idle and 2.5 CPU ms/s. Two
  connected readers added 2 MiB idle and about 5 MiB at peak, with 1–6 gaps
  over 200 ms per run (longest 209 ms). The binary grew 2.05 MB (5.2%).
- **Not tested:** Safari trust, lock and unlock, Wi-Fi change, Mac sleep, the
  firewall prompt, guest Wi-Fi, a packaged app and battery use.
- **Not repeated:** the paired SSE and long-polling comparison. No polling
  transport was built. Revisit if half-second stalls recur on the phone.

Differences from the plan: the live reply is plain text until it is saved, and
device sessions live in the mobile crate, not a separate Identity package.

## Recommended implementation

**Build a read-only monitor with one foreground Server-Sent Events (SSE)
stream.** The first demonstration is a phone joining an already running
chat, seeing a question, leaving the browser and returning to the exact
saved answer. The Mac keeps running when the phone disconnects.

**Prototype scope ends after phase 3.** Start with a scripted provider and a
temporary database. Use HTTP only for disposable synthetic fixtures. Require
trusted HTTPS and Mac-approved pairing before exposing personal chats.
Leave sends, approvals, stops, settings and release work in phases 4–7.
Future commands can use ordinary authenticated HTTP requests.

| Decision | Why this fits | When to reconsider |
| --- | --- | --- |
| One in-process web adapter, composed in desktop | Reuses the queue, provider sessions and database. A second process would need authenticated IPC and another lifecycle. A GPUI bridge loses unopened chats. | A requirement to run after quitting the Mac app. |
| One SSE stream for the visible screen | The [phone comparison](#phone-comparison) favored SSE on HTTP traffic and server CPU during streaming. Fetch older history separately. | Investigate the 603 ms stall on the Rust build. Reconsider paced polling if repeated tests show a material responsiveness or recovery penalty. Ship one transport. |
| Embedded React and TanStack Router | A locked Vite build produces HTML, CSS and JavaScript for Rust to embed. The Mac sanitizes Markdown and the reader renders live text as plain text. | Rebuild the checked-in assets when the phone UI changes. |
| Axum with a maintained TLS integration as the first candidate | Fits Tokio and avoids extending the hand-written MCP parser. Keep HTTP types in the adapter. | Compare incremental dependencies, binary size and shutdown behavior against the existing build before adoption. |

### Prototype milestones

1. **Prove the path with synthetic data.** In parallel, test Safari trust
   (phase 0) and build a windowless reader from the existing queue and SQLite
   (phase 1). Start with one unopened chat. Compare its live text, pending
   state and saved answer with the Mac at each transition.
2. **Protect the empty service.** Compose the listener in desktop using its
   existing Tokio runtime. Serve the embedded shell and a synthetic stream
   through the same pairing, expiry and revocation paths as the monitor
   (phase 2). Keep HTTP types out of Application.
3. **Connect the two screens.** Wire the list and selected chat to that
   reader, add bounded history, then exercise the recovery cases below
   (phase 3). Disable the listener to roll back. No mobile queue, replay
   store, alternate transport or database migration is planned.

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
measurements before claiming negligible cost. See the [local resource probes](#local-resource-probes) for the first comparison.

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
   If the revision advanced during the read, send the newer state next. Never hold a database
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
4. Authorize each read, stream and command. Recheck session and chat access
   before emitting private data. Expiry and revocation must interrupt even
   idle streams and cancel pending writes to the socket. Clear the phone
   view on contact and reject further access.
   Revocation cannot erase data already seen. Accepted work continues. Require Mac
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
request bytes, write duration, output and request rates. Avoid logging bodies,
cookies, codes or raw provider errors.

**Gate.** An unpaired browser cannot read even titles. Test invalid Host,
cross-site writes, simultaneous pairing, expiry, revocation during an idle or busy stream,
disabled access, bind conflicts and quit with clients connected. A silent
TCP peer must not block other TLS handshakes. Bound handshake concurrency
and duration separately from authenticated streams. Verify the
physical trust path before connecting real data.

### 3. Deliver the monitor

| Surface | Contract |
| --- | --- |
| Project and chat list | Saved unarchived chats grouped by project, including unassigned. Return IDs, titles, activity, queue counts and attention indicators. Keep selection local. |
| Chat detail | A bounded transcript page, one live segment, effective status, queue pause reason and safe pending summaries. Show unsupported actions as “Continue on Mac”. Preserve scroll when loading older rows. |
| Live refresh | One same-origin EventSource for the list or selected chat. The first event supplies current state. The selected chat also receives relevant navigation changes. |

Use keyset pagination on `(created_at, id)` in descending order, scoped to
the authorized chat. Reverse each page for display. The [original migration](../crates/database/migrations/0001_create_chat_history.sql)
already indexes this order. A temporary SQLite 3.49.1 probe read 10,003 rows
with tied timestamps in pages of 37 exactly once while adding a newer row
between pages. The query plan used the existing index. Test the production
SQLx query separately, including large individual messages and deletions.
Limit both rows and encoded bytes. Fetch a bounded preview before allocating
a large body, indicate truncation and let the reader fetch more by message ID.
Advance the page cursor only past rows actually returned. Test a single
oversized row, multibyte text and JSON escaping so pagination always progresses.

For streaming, send a suffix only when message ID, replacement generation
and UTF-8 byte offset match. On replacement, mismatch or reconnect send the
current bounded text. Apply a suffix once at the expected offset. A 64 KiB
answer delivered in 256-byte increments would otherwise resend 8,421,376
body bytes as full prefixes. This is arithmetic, not a network benchmark.

#### Stream behavior

- **Open.** Subscribe before reading. Start each stream with a bounded
  snapshot containing the host epoch, revisions and visible state. Discard
  events and history responses from earlier screen or session generations.
  A new connection always starts fresh. No replay cursor is required.
- **Update.** While text is changing, combine suffixes on the server for
  about 100 ms. Stop the timer when idle. Immediately publish waiting,
  approval, failure, stop and completion state with the latest text or
  committed tail. Never let a delayed batch overwrite a terminal state.
  Reconcile on deletion, archive or identity mismatch. Remove inaccessible
  detail from the screen.
- **Bound slow readers.** Keep the latest revision per subscription.
  Never await a socket in the queue observer. Bound output bytes and write
  time. Close a stalled connection and rebuild from a fresh snapshot.
  Apply received updates in order and render at most once per browser frame.
- **Recover.** Close the old source on navigation or backgrounding. On
  return, reconnect and replace stale state. On transport error, explicitly
  close EventSource before scheduling a retry with capped backoff. Check
  the session via an ordinary authenticated read so a revoked browser
  stops retrying and clears its view. Use a low-frequency heartbeat to
  detect a silent dead connection and measure its idle cost.

#### Verify the Rust prototype

Repeat the [phone comparison](#phone-comparison) with the desktop release
build and trusted HTTPS. Use a temporary polling comparator only for the
experiment. Keep workload, batching and connection conditions equal. Record
production, write, receipt and next-frame times separately. Check what the
user sees when updates arrive together, especially a pending approval.
Include deliberate slow reads, lock and unlock, app switching, network loss,
host sleep, restart, expiry and revocation during an active stream.

Require exact final text, no duplicate messages, current pending state and
no impact on desktop execution after every recovery. Keep failed attempts
in the results. If half-second foreground stalls recur, isolate where they
arise before choosing the release transport. Compare paired CPU, memory,
idle wakeups and bytes against the unchanged desktop and the disabled
build. Measure phone energy separately if possible. HTTP byte counts alone
cannot establish battery impact.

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
are local API calls. The reviewed 0.8.0 baseline had no mobile endpoint.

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

## Phone comparison

The December 23 phone run completed all 24 checks without an interrupted
attempt. A temporary Node server on the Mac sent synthetic text over LAN
HTTP. After two warmups, each workload ran in four randomized pairs, with
each transport first twice. Only one transport ran at a time. Each also
had one idle, one forced disconnect and one background check.

| Median per foreground trial | SSE | Long polling |
| --- | ---: | ---: |
| Requests for 56 updates | 1 | 56 |
| HTTP traffic for 4,419 bytes of text | 9.3 KiB | 41.5 KiB |
| HTTP traffic for 35,576 bytes of text | 40.5 KiB | 72.6 KiB |
| Server CPU for the smaller answer | 32.6 ms | 63.4 ms |
| Server CPU for the larger answer | 34.9 ms | 65.3 ms |

All 16 streaming trials delivered all 56 steps and reconstructed the exact
text. SSE used less HTTP traffic and CPU in all eight pairs. Process memory
overlapped. HTTP estimates exclude test control requests, TCP and TLS.
These results replace the initial revision-only phone test for transport
selection. They do not predict Rust resource use or phone battery life.

**Smoothness remains open.** Nine gaps over 200 ms occurred in one SSE
trial. The longest was 603 ms versus 192 ms across polling trials. The
server attempted writes about 101 ms apart during those gaps. Several
browser callbacks then arrived together. The test did not isolate socket
buffering, Wi-Fi or browser scheduling, or measure actual paint time.

After a forced interruption with a shared 750 ms retry delay, first delivery
took 767 ms for SSE and 880 ms for polling. After about 12 seconds hidden,
first delivery took 50 ms and 108 ms respectively. Both recovered the
missing text by requesting a suffix from the fixture. The prototype must
also prove recovery from a fresh snapshot after the host loses its live
buffer. Each scenario ran once per transport. Visibility events
confirm the page was hidden but cannot distinguish locking from switching
apps. These timings establish recovery in those cases, not a speed ranking.

## Local resource probes

Exploratory runs on an Apple M3 with 24 GiB, macOS 26.7.3 and Rust 1.99.1,
based on `c66145e`. Only synthetic data and offline playback were used.
The temporary experiments are outside the shipping app.

### Desktop playback

The [offline baseline](../benchmarks/results/20261223T022923.631916Z-191d53adfa6a.json)
completed three launches and three history cycles per launch during a
concurrent build. Median app footprint was 67.1 MiB idle, 140.8 MiB at
the sampled streaming peak and 85.6 MiB afterward. The work peak including
the playback helper was 148.6 MiB.

For paired trials, a scratch build copied assistant deltas and replacements
from `watch_queue` into a single watch buffer for the benchmark chat.
Two HTTPS clients fetched suffixes. One waited 350 ms between reads.
The normal desktop path continued through persistence and frame capture.
This only exercises a single recorded response. Multi-chat reconciliation,
authorization, browser rendering and device sleep remain open.

The [short comparison](../benchmarks/results/20261223T023147.053041Z-6c5b450656f2.json)
used three randomized pairs with one-second settling. Even the unchanged
app ranged from 68.7 to 121.1 MiB idle. Use a longer settling period before
attributing a memory difference to networking.

The [repeat with three-second settling](../benchmarks/results/20261223T023312.276149Z-e07103855c24.json)
used three randomized pairs, 500 ms sampling and no history cycles.
These are medians across launches, with app-only physical footprint.

| Measurement | Unchanged | Two HTTPS readers |
| --- | ---: | ---: |
| Initialization to UI ready, excluding executable load | 415 ms | 331 ms |
| Idle | 66.68 MiB | 67.77 MiB |
| Sampled peak while streaming | 139.33 MiB | 140.05 MiB |
| After completion | 83.81 MiB | 84.53 MiB |
| Submit to completed frame | 4.781 s | 4.796 s |

All 15 launches completed. Both readers matched the 4,419-byte fixture on
all six prototype launches, in 56 and 14 responses respectively. The
roughly 1.1 MiB idle difference supports continuing discovery. Three pairs
on a busy Mac cannot establish a startup improvement or a regression budget.
Repeat with the complete adapter disabled, listening and connected before
release.

### Loopback HTTPS

A scratch release executable used Axum 0.8.9, tokio-rustls 0.26.6, ring
and HTTP/1.1 on an ephemeral IPv4 loopback port. Only the test client
trusted the temporary certificate. The desktop executable grew
from 39,250,608 to 40,281,040 bytes (+0.98 MiB, 2.6%). Cargo reported 15
additional normal/build packages including two for the SSE generator.
The binary included both transports and test routes. Packaged size and
comparable clean build times remain unmeasured.

Two Python clients each reconstructed the same 64 KiB of emoji from 256
updates about 15 ms apart. A Tokio watch channel held the latest revision.
Each row summarizes three runs of about 4.5 seconds. CPU and interrupt
wakeups are server process medians from macOS `proc_pid_rusage`. Bytes
include requests, cookies, headers and response framing per reader, excluding
TLS and TCP overhead. Final lag runs from the last publish to client receipt.

| Strategy | Responses or events per reader | HTTP bytes per reader | Server CPU | Interrupt wakeups | Worst final lag |
| --- | ---: | ---: | ---: | ---: | ---: |
| Immediate long poll | 256 | 142,886 | 58.1 ms | 324 | 0.46 ms |
| SSE | 256 | 80,563 | 41.7 ms | 312 | 0.41 ms |
| Long poll with 100 ms pause | 43 | 78,566–78,567 | 12.6 ms | 312 | 80.3 ms |

In separate 21-second headless runs, the disabled and listening processes
started the idle window at 3.69 and 4.14 MiB respectively. With two parked
clients, polling started at 5.11 MiB and SSE at 5.36 MiB. Two 10-second
renewals per polling client used 0.73 ms of server CPU and six interrupt
wakeups in total. The other modes registered no interrupt wakeups or
measurable CPU during that window. SSE sent no heartbeats. These short
process samples exclude GPUI and cannot predict phone battery life.

The paced client traded display latency for fewer requests. The producer
still woke for each chunk. The later phone test paced both producers equally.
In a separate stress run with 3 ms producer sleeps and 40 ms reader sleeps,
both polling readers caught up in 28 responses within 40 ms of completion.
The SSE readers processed all 256 buffered events and finished about 10.9 s
late. That backlog describes this unbatched consumer, not an inherent SSE
limit.

A default client rejected the test certificate. With explicit trust, a
10-second idle wait timed out normally. After 100 aborted requests the
server still answered, a disconnected reader resumed from revision 1 at
99 and a full refresh matched all bytes. One silent socket delayed the
next connection by 945 ms in the prototype's serial one-second handshake
loop. Do not ship that accept loop.

### State and history

- **Stalled readers.** A release-mode Tokio watch channel processed 1,024
  successive 64 KiB answers in 256-byte UTF-8 chunks. With 0, 2 and 32
  subscribers that never read until the end, the one reused string retained
  65,536 bytes of capacity. Every subscriber saw the exact final answer.
  Peak process footprints were 1.08, 1.17 and 1.19 MiB respectively
  (`/usr/bin/time -l`, one run each). This tests coalescing for one active
  segment. It does not bound the number of active chats or HTTP buffers.
- **History size.** SQLite 3.49.1 with the original migration, 10,000 rows
  of 4 KiB and 100 rows per timestamp used the existing index for a deep
  keyset page. Python UTF-8 JSON for 50 recent rows grew from 205,750 to
  2,298,806 bytes after replacing one body with 2 MiB of emoji. Selecting
  the first 1,024 characters per row reduced that page to 55,222 bytes.
  These are example payloads. A character limit alone cannot enforce a
  byte budget.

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
Safari, LAN trust, installed DMG checks and production performance remain
unverified. The temporary listener used synthetic data only. No runtime
changes ship in this review.
