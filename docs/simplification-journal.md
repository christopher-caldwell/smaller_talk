# Simplification journal

## Review order

Review one area at a time, including its tests. Earlier targeted fixes count as evidence within a section. Close a section when its remaining opportunities would add more complexity than the measured benefit warrants.

| # | Area | Scope | Status |
| --- | --- | --- | --- |
| 1 | Desktop state and editing | Tab and pane lifecycle, sidebar, composer, drafts, retained editors | Closed |
| 2 | Provider execution | Codex and Claude startup, session reuse, transport, streaming, cancellation, shutdown | Closed · Haiku live check blocked |
| 3 | Conversation and queue | Turn assembly, context, ordering, steering, retries, approvals, compaction | Closed |
| 4 | Storage and recovery | SQLite queries, transactions, migrations, startup recovery, retention | Closed |
| 5 | Transcript and response display | Markdown, selection, layout, shortening, display caches | Closed |
| 6 | Linked chats and agent tools | Ask, delegation, notes, local tool server, follow-ups | Closed |
| 7 | Scheduling | Timers, run admission, timeouts, history and notifications | Closed |
| 8 | Workspace and customization | Projects, search, settings, skills, instructions, attachments | Closed |
| 9 | System integrations | Browser, annotations, Git, terminal commands and process cleanup | Closed |
| 10 | App wiring and engineering tools | Startup, package boundaries, diagnostics, dependencies, benchmark and test infrastructure | Closed |

## 2026-12-15 · Desktop chat state

Baseline is the working tree after the queue and sidebar pass. The question for this pass is what the shell needs to keep after a render or tab close.

- Shortened replies went through the same model, prompt and source hash checks when received and again during text, badge, control and command rendering. The original answer is immutable once saved. A successful change of rewrite model already invalidates the cache.
- A search jump had two scroll implementations and a window-wide map. A close before loading could leave the target for a later open.
- Clearing a Rust hash map drops entries but retains capacity. Closed chats keep their composer, so per-transcript allocations can also survive until deletion.
- Keep drafts, running work and command results. The last of these must survive a tab close per the command feature. Keep the original answer for exact suffix matching so shortening cannot replace earlier content.

### Changes and checks

[Rewrite display](../crates/desktop/src/shell/rewriting.rs) validates stored and incoming variants once, then keeps the shortened text and its visibility together. Switching models drops both. The command test now sends a stale answer followed by a valid one through the actual result handler.

[Chat state](../crates/desktop/src/shell.rs) owns the pending jump and releases it on close. Closing an idle transcript now drops the rich text, attachment, horizontal scroll and command source maps, including their allocated capacity. A running command still delays release. The tests check both sides of that boundary.

[Pane actions](../crates/desktop/src/shell/pane_view.rs) and tab changes leave active-tab persistence to the existing session save. Startup reuses the parsed tab list. Closing a tab searches its neighbors in place, skipping chats visible elsewhere. The session format is unchanged.

The pass removed 49 net production lines and added five net test lines. All 108 desktop unit and UI tests and eight settings and display integration tests passed. Release build, desktop Clippy with warnings denied, formatting and diff checks passed. The Rust playbook's TEST4 applies to application use cases. These checks exercise desktop behavior, so the UI tests stayed with GPUI.

### Memory and timing

Native release playback used the existing offline workload with three history cycles per run. The first three pairs isolated the cache and search changes before the last tab cleanup. Median results follow. Memory is in MiB.

| Build | Peak work footprint | History peak, app only | After last close, app only | Submit to frame |
| --- | ---: | ---: | ---: | ---: |
| Previous pass | 143.83 | 142.14 | 141.25 | 4.766 s |
| Cache and search changes | 142.75 | 140.86 | 137.85 | 4.780 s |

A separate final pair including the tab changes measured 144.08 → 144.49 MiB peak work footprint, 143.56 → 140.30 MiB after the last close, and 4.797 → 4.777 seconds to frame. All eight runs completed. All 32 tab-close events recorded zero transcript and original-answer bytes, including the baseline. These counters exclude map capacity and composer state. The host was busy and this workload reopens the same history, so neither a durable memory improvement nor behavior across many distinct chats is established.

**Next investigation.** Measure retained composers after opening and closing many distinct chats. Check whether editor history or subscriptions account for meaningful growth before changing ownership. Preserve unsent drafts and command results in any experiment.

## 2026-12-15 · Distinct chats and composer allocations

**Stop here on closed-chat eviction.** Visiting 100 different empty chats retained about 1.32 MiB more live Rust allocations than visiting one chat 100 times. The count grew with distinct chats. Reclaiming that space would mean deciding when to discard undo history and how to restore editor state alongside deferred questions, drafts and command results. The observed saving is small for ordinary use.

### What was measured

A disposable GPUI test used the existing desktop harness, a real temporary SQLite store and 100 saved chats. It counted requested bytes still live through the Rust global allocator after 100 open and close cycles. Each run also opened and closed one warm-up chat. The last two columns show diagnostic releases in the test process only.

| Workload | Closed chat states | Live MiB | After dropping editors | After clearing states |
| --- | ---: | ---: | ---: | ---: |
| Same chat 100 times | 2 | 6.35 | 6.33 | 6.32 |
| 100 distinct chats | 101 | 7.68 | 6.62 | 6.33 |
| 100 distinct chats, typing “resume here” in each | 101 | 7.75 | 6.62 | 6.33 |
| Drop each distinct chat on close in the test | 1 | 6.13 | 6.12 | 6.12 |

Dropping editors released about 1.05 MiB for the empty chats. The remaining state accounted for about 0.30 MiB. Short drafts added about 77 KiB across 100 chats. This does not establish a bound for large edits. The Mac was locked and both native trials timed out before the first frame. These figures cover live Rust allocations in the test harness only. They exclude allocator slack, native UI allocations and graphics memory.

### Work worth removing

[Skill handling](../crates/desktop/src/shell/skills.rs) cloned the entire skill catalog on each composer change. The handlers now borrow entries and text, taking an owned draft only when a send must wait for discovery. The [composer](../crates/desktop/src/composer.rs) queues editor content and selection without copying attachment metadata, and replaces skill links in place.

An isolated probe called the composer change handler 100 times with a 960-byte plain draft and 100 synthetic skills, excluding persistence and rendering. All three batches requested 4,205,700 bytes each before and 6,700 each afterward. These are cumulative allocations, separate from retained memory. The probe stayed outside the product and test suite.

The change removed five net Rust lines. All 108 desktop tests passed, including skill token restoration, undo, IME and paste. Desktop Clippy with warnings denied, release build, formatting and diff checks passed. Revisit eviction if long editing histories or a real session show sustained memory pressure.

## 2026-12-15 · Provider execution

### What changed

- [Codex](../crates/infrastructure/src/codex.rs) moves the prompt and input blocks into JSON requests. The two startup readers share reply matching and take ownership of the result. Streaming deltas reuse existing item IDs. Model and skill discovery send unused stderr to the null device.
- [Claude](../crates/infrastructure/src/claude.rs) moves encoded images into a shared user-message builder for sends, steering and retries. Retry inputs are consumed in order without cloning the queue.
- [Process tracking](../crates/infrastructure/src/live_processes.rs) now owns both providers’ stderr draining and exit diagnostics. The reader retains at most 16 KiB and continues draining noisy children. The buffer grows only when a provider writes to it.
- The Rust playbook’s IN2 and IN3 support keeping this shared resource handling in Infrastructure. The session managers remain separate. Codex discards parked frames while tracking commands and closes stdin to shut down. Claude must preserve unsolicited follow-ups and needs a termination signal.

### Measurements

A disposable release build of the protocol tests exercised the real Rust adapters against local CLI fixtures. Five alternating before and after pairs per provider ran in fresh processes. These medians measure the test process with macOS `/usr/bin/time -l`. They do not measure the desktop app, external CLI memory or real model latency.

| Workload | Peak RSS before | Peak RSS after | Test duration before → after |
| --- | ---: | ---: | ---: |
| Codex, 8 MiB of synthetic prior context | 63.58 MiB | 39.42 MiB | 1.04 → 1.05 s |
| Claude, 8 MiB of synthetic image bytes | 47.59 MiB | 36.83 MiB | 0.78 → 0.78 s |

Large inputs expose the cost of repeated copying. Ordinary short prompts should save much less. The production source files shrank by ten lines in total and the protocol fixtures grew by five. Tests now send unrelated replies during both Codex startup phases and check Claude’s message envelope, context and image ordering.

105 offline tests passed, including process reuse, cancellation, shutdown, background work, steering, permission handling and compaction. Workspace Clippy with warnings denied, formatting, diff checks and the desktop release build passed.

### Live checks and stopping point

The opt-in skill tests ran from a temporary copy with the default-model fallback removed. GPT-6 Luna passed the synthetic image, multiple skills and resumed-turn checks. Claude discovery first failed on invalid YAML in the personal issue-prs skill. With project-only discovery, Claude Haiku 5.5 reached the provider and returned an authentication error. The CLI reported no active sign-in in the test environment. Live Haiku verification remains open. No alternative models were used.

Stop here on provider execution. Sharing the session managers would require policy branches for follow-ups, parked output and command lifetimes. The measured wins came from ownership of payloads. In section 3, check how many copies of a turn or retry are made before the adapter receives it. In section 8, examine how one unreadable skill affects discovery of unrelated skills.

## 2026-12-15 · Conversation and queue

Queue commands now travel with their chat ID. That removed a second match over all 20 variants just to route errors. Dispatch and steering take ownership of the queued draft. Sending, archiving and compacting share one reservation guard. Sending and compaction check the same session identity, with retries still requiring a new session.

Retries load saved attachments once per history transfer. The old path repeated that query per accepted steering input and searched history twice per file. The new path tracks included IDs only when files exist. Turn setup moves its instructions, settings and workspace into execution after saving the turn. The retry test now checks the accepted attachment on both the steering input and the provider request.

All 26 queue tests and 93 application tests passed in the focused runs. Stop here. Approval prompts tied to a live turn and offers that can outlast it need distinct lifetimes. Keeping separate persistence and provider snapshots lets the app recover failed sends.

## 2026-12-15 · Storage and recovery

- Message writes now use one checked insert and row conversion. Turn start, accepted input and standalone attachment writes share the attachment insert loop on their caller’s transaction. The restart fixture uses the production steering write and fixed timestamp spacing. This removed a test-only write API and two sleeps. Net reduction of 67 source and test lines, excluding generated SQLx metadata.
- Search selects active or archived chats in SQLite before joining messages. Ordered rows let Rust check only the last hit and lowercase a matching body once. Unicode matching, hidden projects, newest matching message and the 50-chat limit stay in Rust.
- SQLite 3.49.1, in-memory migrated schema, 100 chats (90 archived), 40 messages of 4 KiB each. Seven alternating timed full reads after warmup returned identical ordered message IDs. Active search transferred 400 rows instead of 4,000, median 12.83 → 0.85 ms. Archive search transferred 3,600, median 9.99 → 6.35 ms. This Python query probe measures neither app RSS nor UI latency.
- Offline database Clippy with warnings denied and 54 tests passed across message queue, workspace, navigation/archive, chat history, skills and instructions. One opt-in live test was skipped.

Stop here. Separate creation, migration and startup, the queue writer reservation, interrupted delivery review, and attachment retention across drafts and queued messages protect distinct recovery cases. A search index would add migration and synchronization work without evidence the remaining scan is a bottleneck.

## 2026-12-15 · Transcript and response display

- Reviewed transcript, selection, Markdown, code highlighting, shortening, and their tests. Removed 62 net lines across four desktop files. Replaced the per-span search and sorted boundary set with a single walk over ordered, nonoverlapping spans. Selection still overrides code backgrounds. GPUI measures code lines directly. Selection skips grapheme scans at text edges. Copy feedback and the Markdown cache lookup each have one implementation.
- The parser now inherits the active style at balanced tags. Tables retain their individual cells and no longer allocate an unused joined copy. Kept bounded caches, distinct copy indicators and shortening's source recheck and correction attempt. The latter protect against stale results and malformed rewrites.
- Temporary comparisons matched 11,520 GPUI run cases and 17,856 nested Markdown prefixes. In a local optimized harness using the existing GPUI build, 20 iterations of 4,096 highlighted spans averaged 14.61 ms before and 0.34 ms after. This measures run construction alone. Desktop binary 108, settings/display 8, layout memory 1 and application rewriting 5 tests passed. Desktop all-target Clippy passed with warnings denied.
- Stopped when remaining changes would alter cache lifetime, sharing across views, or shortening policy without evidence of an additional benefit. No new benchmark infrastructure or live calls.

### Native follow-up to sections 1 and 5

With the desktop unlocked, an isolated release probe opened 100 seeded four-message histories in batches of ten. Each open checked the active ID and message count. Each close checked the empty tab state. All reported zero transcript and answer-cache bytes. The first attempt had too few samples during rapid opens. Holding the last chat in each batch open for 0.8 seconds fixed sampling. The measurements below use medians over 0.8 seconds after closing.

| Workload | App footprint before | After 100 closes |
| --- | ---: | ---: |
| One chat revisited | 142.72 MiB | 144.08 MiB |
| Distinct chats | 143.11 MiB | 179.36 MiB |
| Distinct, discarding inner editors in a temporary build | 143.11 MiB | 174.44 MiB |
| Distinct, releasing the selection group | 142.06 MiB | 142.72 MiB |

A separate run grew from 143.49 to 175.69 MiB and ended at 173.56 MiB after revisiting all 100. The retained data belonged to each visited chat. The earlier empty-chat test never painted these layouts.

Closing a tab cleared the selected range but kept the last frame’s text layouts for drag hit testing. The shell now replaces the selection group when it releases the transcript. The GPUI close test failed on the retained layouts before the fix and passed afterward. Editors, undo history, drafts and command results stay intact. The probes used disposable copies and a busy Mac. No eviction policy or extra allocator calls.

## 2026-12-15 · Linked chats, agent tools, delegation and follow-ups

- Removed a second copy of MCP parameters, released the raw HTTP request (up to 4 MiB) before approvals, moved JSON results into replies and skipped write schemas for read-only callers. Reused the provider parser and linked-chat setting check.
- Claude now uses the first start to mark a run active, eliminating the ended-ID set, duplicate ID matcher and second event vector. Codex borrows thread IDs on frames that emit no change. Net change from the incoming workspace was 29 fewer production lines and 16 more test lines.
- 77 tests passed across linked chats, agent schedules, queue, chat delegations, domain and infrastructure. Added mixed notification/batch and late start coverage. Formatting and strict library Clippy passed. This is structural allocation evidence, with no live-provider or RSS claim.
- Stopped at privacy and delivery boundaries. Caching origins across turns adds invalidation and recovery work. The queue marker protects restart behavior, and repeated delegate finishes can supply a missing report or duration.

## 2026-12-15 · Scheduling

- A successful schedule action already emits a change event. Removed the second direct summary reload, saving one schedule list and one latest-run lookup per schedule when settings are open. Row failures still reload to reconcile notices.
- The editor keeps only the enabled flag and creation time from the old schedule. Fields take ownership of the title and prompt, and model choices use a single pass over the catalog. Runs move their prompt into the draft. Deleting a schedule releases its cached title, and turning scheduling off takes the pending queue without copying it.
- Title, prompt and repeat-only agent edits skip two project and model lookups. Changes to execution or limits still compare approval details. Net reduction of 26 production lines.

30 scheduler tests passed across domain, application, SQLite-backed runs, agent tools and desktop, plus application and desktop Clippy with warnings denied. A disposable GPUI check opened and saved a disabled weekly schedule from SQLite. The multiline prompt, cadence, creation time and all other stored values round-tripped unchanged.

Stop here. Clock changes, missed runs, waiting for approval, deadlines, startup interruption and chat retention have different consequences and direct coverage. Replacing the latest-run lookups with a joined summary query would add mapping and ordering complexity without a measured need at this workload.

## 2026-12-15 · Workspace and customization

- Reviewed projects, hidden-project and archive search, settings, instructions, skills and attachment handling. The seven edited Rust files lost 13 net lines including the added regression coverage. Provider lookups borrow preferences and share a default. The new-chat fallback still prefers an enabled configured choice, then a visible catalog default or first visible model, then an enabled provider. Global and project instructions now share loading and failed-save handling. Previewing avoids copying the whole instruction snapshot.
- A scratch allocator probe called model visibility 1,000 times with an executable and 12 hidden models. Cumulative requested bytes fell from 1,038,000 to zero. This isolates the getter. No claim about total app memory follows. The 60-second skill cache now releases expired workspaces on the next successful catalog fill. Resolving a skill name avoids two temporary vectors.
- Claude's scanner reached the personal issue-prs skill via a symlink. Its unquoted YAML description contains a colon followed by a space. Malformed frontmatter now leaves the fallback command unavailable while unrelated skills remain usable. Exact-name searches with no results reuse the existing unavailable reason. No personal files changed. Codex uses its own discovery protocol. Filesystem and provider failures still surface as errors.
- Extended existing tests for expired workspace catalogs and malformed personal skills that shadow project commands. 161 targeted tests passed across four crates. One authenticated dual-provider test remained ignored. Formatting, diff checks and all-target Clippy for those crates passed. Verification used fixtures and no new live provider calls.
- Stop here. Project filtering before the result limit and Unicode matching have distinct jobs. Import, send and steering check files at different times with different failure handling. Combining those policies or changing search storage would add risk without measured need.

## 2026-12-15 · Browser, annotations, Git and commands

- Git now uses the accepted status to request the PR link. A one-off GPUI check with real local Git and a stub gh recorded exactly one status scan (rev-parse, status, numstat) and one gh invocation on first load and again after a branch change. Previously a changed identity started another full scan.
- A single RichText owns the diff. Adjacent same-color lines share one highlight. A synthetic 1 MiB addition with 524,288 lines produced one range, previously one per line. Combined the two file-preview readers, released Git buffers before later awaits and stopped building untracked previews past the display cap. Kept the binary, UTF-8 and symlink cases.
- Browser annotations share screenshot cleanup for deletion, failure and completion after deletion. Draft text, attachment lists and pin IDs now move or borrow where possible. Kept WebKit teardown, bounded terminal scrollback, process-group stop escalation and provider stderr draining separate because their lifetime and cancellation rules differ.
- 61 tests passed across Git, PTY, process cleanup, browser/image, shell commands, run blocks and a new highlight regression. The one-off GPUI check was removed after verification. Formatting, diff checks and strict desktop/infrastructure Clippy passed. Net three fewer lines including tests. No RSS or interactive WebKit claim. Further unification would couple streaming process pipes to capped file previews or change UI selection behavior.

## 2026-12-15 · App wiring and engineering tools

- Startup used to discover each executable, create adapters to recover their paths, then repeat discovery to apply preferences. Startup and settings saves now share resolution. Explicit environment overrides still win over saved paths, PATH and the provider-specific fallbacks. The router starts with the correct enabled flags and paths. Removed redundant development dependencies and feature declarations.
- The diagnostics gatherer finds the first and last matching event without collecting timestamp strings. It builds the evidence JSON once and trims that value in provider-first order. Preserved the event window, bundle redaction, timeouts and log rotation.
- Cargo metadata confirmed the five-package dependency direction in WS1 and WS2. The desktop entry point still owns composition under C1. Five SQLite-backed suites for chat history, creation, navigation, skill persistence and workspace errors moved to Application under TEST4. Eight test setup paths now share a migrated SQLite store. Reopen tests still close and reopen the real database.
- The remaining mixed suites in Desktop include provider smoke commands and private test adapters. They remain a TEST4 gap. Moving the files alone would leave the same doubles and break documented commands. Revisit them when changing their contracts. Keep the benchmark harness separate from disposable investigations.

### Combined evidence

The comparison starts at the working tree after provider execution. Sections 3–10 and the layout fix removed 292 net lines under crates, including tests and manifests. This excludes generated SQLx metadata, earlier edits and the journal. The final release replayed 100 distinct histories, with footprint moving from 142.20 to 142.83 MiB. All 100 opens matched their expected chat and message count. Every close reported zero transcript and answer-cache bytes. The layout assertion covers the gap in those two counters.

The stock offline benchmark completed three paired comparisons with three history cycles per run. Median results follow.

| Metric | After section 2 | Final |
| --- | ---: | ---: |
| Sampled peak footprint during work, app and helpers | 143.97 MiB | 142.72 MiB |
| Sampled peak RSS during work, app and helpers | 150.64 MiB | 150.62 MiB |
| App footprint after the final fixed-history close | 140.08 MiB | 139.84 MiB |
| Submit to completed frame | 4.772 s | 4.781 s |

The host was busy, including concurrent test runs. These small differences do not establish a speedup or performance equivalence. Reopening the same history misses the per-chat layouts that the distinct-history workload exposed. Only native rendering needs the Mac unlocked. SQLite tests, GPUI test windows, fixture providers and static checks run without a visible desktop.

Final checks passed with 438 Rust tests, 9 ignored live tests and 68 Python tests. Workspace Clippy with warnings denied, formatting, diff checks and the locked desktop release build passed. Claude CLI still reported no active sign-in. No new live calls were made in sections 3–10. Interactive WebKit behavior was not exercised.

Stop here across all ten sections. The next useful signal would be a real workload showing growth after reopening already visited chats, pressure from long-running commands, or a reproducible slowdown. Preserve the distinct-history workload as a comparison point before adding cache limits.
