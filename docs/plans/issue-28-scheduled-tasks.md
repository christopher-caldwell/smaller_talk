# Plan: scheduled tasks (#28)

Issue: https://github.com/christopher-caldwell/smaller_talk/issues/28 ("Explore scheduled tasks. Gotta make sure to keep memory low"). Research brief, written 2026-12-09. The first pull request is built; see "As built" under the design. Line references are as of `4ac8ed8`; each also names its function, so search by name if they have moved.

The goal: the user saves a prompt with a cadence, and the app runs it as an ordinary chat at those times without anyone at the keyboard. The idle cost must be close to nothing.

## Inventory: what exists today

| Area | State | Where |
| --- | --- | --- |
| Scheduler | None. No schedule table, timer service or cadence parsing | — |
| Starting a chat without the UI | Works. Chat, settings and first queue entry are written in one transaction, then the queue runs it | `ChatService::start_chat` (`crates/application/src/lib.rs:1646`) |
| Sending to a chat with no open view | Works, and starts a provider process if needed | `QueueCoordinator::enqueue` (`crates/application/src/queue.rs:255`) |
| "Turn finished" signal | `QueueEvent::Finished(chat, Result<(), QueueError>)`. The linked-chat watcher already sits between the coordinator and the desktop | `LinkedChatService::watch` (`crates/application/src/links/watch.rs`) |
| Stopping a turn from a service | Through the queue coordinator | `QueueCoordinator::stop` (`queue.rs:343`) |
| Background turns | A chat with no view keeps only a small record (activity and a pending interaction) | `BackgroundTurn` (`crates/desktop/src/shell.rs:82`) |
| App with no windows | Stays alive. GPUI's default quit mode on macOS is explicit, and `on_reopen` reopens the window | `crates/desktop/src/main.rs:354` |
| Second app instance | Nothing prevents one. No lock file or instance check was found | — |
| Notifications | None in the desktop crate | — |
| Local time | Available: `chrono` has the `clock` feature in the application and desktop crates | `crates/application/Cargo.toml` |
| Chat list | Every chat is loaded at startup, archived included, with no limit | `list_chats.sql` |

Existing rules that shape the design:

- **Every chat with queue rows restores paused after a restart** and needs Resume (`recover.sql`). A chat created after startup is not affected.
- **The 10-minute inactivity limit is off while a turn waits on an approval or question** (`claude.rs:426`, `codex.rs:388`). An unattended turn that asks for something waits forever.
- **A user-role message without an origin resets the linked-chat loop cap** for that chat (`user_message`, `links/watch.rs:162`). A recurring prompt sent into an existing parent chat would reset it on every run.
- **`message_origins` cannot describe a schedule.** `kind` is limited to brief, message or note, and `origin_chat_id` is required (migration `0010`).
- **Tokio timers do not advance during system sleep on macOS.** A single long sleep would fire late by however long the Mac slept.
- **Any drawn frame makes the Apple GPU driver hold about 54 MiB for about a second** (`docs/plans/issue-32-steady-cursor.md`). A schedule firing must not start a repaint loop.
- **Startup does not migrate.** A new table means running `db-migrate`.

## Memory

- **The scheduler itself:** one Tokio task and a few SQLite rows. With no enabled schedule it waits on a notification and holds no timer.
- **The run is the cost.** Each run starts a provider process. The only figures on record are old single runs (about 235 MiB for a Codex app-server child, about 47 MiB for its launcher); they need re-measuring.
- **Keeping the app open is a cost too.** "Only while the app is open" means a resident app, about 63 MiB idle by the issue-32 figures, to run a few minutes of work. See "Who owns the clock".
- **Claude keeps one warm process for 120 seconds** after a turn (`claude/session.rs:19`), in a single slot. A scheduled run in another folder replaces the process the user was about to reuse.
- **Simultaneous runs multiply processes.** Runs must be started one at a time.

## Who owns the clock

Two designs:

| | In-app scheduler | launchd job calling a `run-task` command |
| --- | --- | --- |
| Idle cost | The app must stay open | Nothing between runs |
| Survives quitting the app | No | Yes |
| New machinery | A timer task | An instance guard, a handoff to the open app, a headless run path, plist install and removal |
| Risk | Missed runs when the app is closed | Two processes on one database if the guard is wrong |

**Chosen for the first pull request: the in-app scheduler.** This is my choice, not yet confirmed by Christopher. It is the smaller step, and a later launchd job would call the same "run this schedule now" path, so little is thrown away. The launchd route stays open as a second step.

## Design (first pull request)

### Setting

A new "Scheduled Tasks" settings tab, off by default, like Browser, Run button and Linked Chats. With it off, no scheduler task runs and nothing changes. The tab lists schedules and has the create and edit form.

### Storage

Migration `0011_schedules.sql`:

- `schedules`: id, title, prompt, project or folder, provider, model, effort, permission mode, cadence, enabled, `next_due_at`, `keep_runs`, `created_at`.
- `schedule_runs`: id, `schedule_id` (cascade), `chat_id` (set null when the chat is deleted), `due_at`, `started_at`, `finished_at`, outcome (completed, failed, stopped, timed out, missed, interrupted, skipped).

`message_origins` is not used. A run's chat is identified through `schedule_runs.chat_id`.

### Cadence

Presets only, in local time: every N hours, daily at a time, weekdays at a time, weekly on a day at a time. No cron syntax.

- A time that does not exist on a daylight-saving day moves to the next valid minute.
- A time that occurs twice runs on the first occurrence only.
- `next_due_at` is stored in UTC and recomputed after every run and at startup, so a time-zone change takes effect at the next computation.

### Scheduler

An application-level service, started after queue recovery and the queue coordinator.

- One task. It sleeps until the earliest `next_due_at`, in steps of at most 60 seconds, and compares wall-clock time on each step. This bounds lateness after system sleep to a minute.
- With no enabled schedule, or the setting off, it waits on a notification with no timer.
- **Each run is a new chat**, created through `ChatService::start_chat` with the schedule's settings and the prompt as its first message, titled with the schedule's title and the date.
- **One run is started at a time.** A run that is waiting for the user gives up its place, so it cannot block the others.
- **Each run has a deadline** (30 minutes by default). At the deadline a run that is still going, or waiting for the user past it, is stopped through the queue coordinator and recorded as timed out.
- **A schedule never overlaps itself.** If its previous run is still going, the new one is recorded as skipped.
- **Missed runs are not caught up.** A schedule that was due while the app was closed or the Mac asleep is recorded as missed and gets its next time. The tab has "Run now". This avoids a burst of provider processes at launch or lid-open.
- **A run cut short by quitting** is recorded as interrupted at the next startup and is not retried.
- **A missing folder** records a failed run and creates no chat.

### Permissions and linked chats

- The permission mode is fixed per schedule and chosen in the form. It defaults to the user's default for new chats. The form says that Supervised and Provider default will wait for an approval nobody sees until the deadline.
- A scheduled run's chat cannot start linked chats: `start_chat` is refused, as it is for a child. One firing is one provider process.

### Retention

Each schedule keeps the chats of its last `keep_runs` runs (10 by default). An older run's chat is deleted when a new run finishes, unless the user has written a message in it. Its native Codex thread or Claude session stays on disk, as with any deleted chat.

### Desktop

- The sidebar shows a run's chat like any other new chat, using the new-chat event the linked-chat service already raises for chats made by a service.
- A scheduled chat shows "Started by schedule <title>" above its transcript.
- A firing draws nothing beyond the sidebar row and its activity indicator.

### As built (first pull request)

Where the build differs from the design above, or settles something it left open. The user doc is [Scheduled tasks](../scheduled-tasks.md).

- **Storage.** `schedules` stores the provider, model, effort and permission mode as their own columns, the cadence as JSON (`{"kind":"daily","hour":9,"minute":0}`), times as UTC milliseconds, and adds `deadline_minutes` (default 30), since the deadline is editable per schedule. `schedule_runs` adds `detail`, the reason a run failed, for the settings tab. A run with no outcome is still going.
- **Every N hours** runs at a chosen minute past every Nth hour of the local day, counted from midnight, so it is stateless and follows the same daylight-saving rules as the other presets. When N does not divide 24 the count starts again at midnight.
- **On time or missed.** A run found within two minutes of its due time starts; later than that it is recorded as missed (`MISSED_AFTER`). One missed run is recorded per look, not one per due time that passed, so a night asleep leaves one row, not a burst.
- **Startup and the setting.** At startup and whenever the setting turns on, each enabled schedule's next due time is worked out again from now. At startup a stored time already past is still handled first, so a run due while the app was closed is recorded as missed. When the setting turns on, nothing is recorded for the time it was off. Turning the setting off records any run waiting for its turn as skipped; a run already going finishes, and its deadline still applies.
- **Deadline.** A run past its deadline is stopped with a new `QueueCoordinator::stop_chat`, which stops whatever turn the chat is running; the existing `stop` needs the queue entry's id, which the scheduler does not have. The timer also wakes for the next deadline, so a deadline is enforced within the same one-minute step.
- **Waiting runs.** A run counts as waiting from a non-deferred approval or question until it is resolved. Waiting gives up the run's place; when it is answered it carries on without waiting for a place again.
- **Run chats.** Titled "<schedule title> · <local date and time>". A second run of the same schedule in the same minute, such as Run now right after a timed run, gets " (2)", the next " (3)"; the count is held in memory, so it starts again after a restart. The chat's settings are the schedule's, never Plan mode. The first message is delivered through the queue at once, as for a chat the user starts.
- **Run now** starts a run at once if none of that schedule is going, without changing the next due time. It is refused while the setting is off.
- **Linked chats.** `LinkStore` gained `is_scheduled_run`. `start_chat` is refused for a run's chat, and `tools/list` leaves `start_chat` out for it, as for a child.
- **Always loaded.** Claude Code defers MCP tools behind its tool search by default, so a tool is a bare name until the agent loads it, and `create_schedule` competes with Claude Code's own scheduling tools. `tools/list` marks `create_schedule`, only where it is offered, `_meta` `anthropic/alwaysLoad: true` (see issue #53 and the linked-chats plan). The other schedule tools stay deferred, and there is still no instruction text: on Codex, schedule requests already reached `create_schedule` in 5 of 5 runs without any, so only `start_chat` gets MCP server instructions (see the linked-chats plan).
- **Retention** counts only runs that made a chat, newest first, and skips a chat with a turn still going. "The user wrote a message" is read as more than one user-role message in the chat (the first is the prompt). Deletion goes through `QueueCoordinator::delete_chat`, and the window drops the chat as if the user had deleted it. Run rows are kept after their chat is deleted (`chat_id` becomes NULL).
- **Settings tab.** The form has three groups, "What to run", "When" and "How". Repeat, day, folder, model, effort and permissions are dropdowns that reuse the settings picker (a `SettingsPicker::Schedule` kind), opening under their button. Text boxes have a thin border that brightens with focus; the number fields and the time are narrow, and the prompt box is about four lines tall and grows. The time stays an HH:MM text field with its validation message. Its text fields exist only while the form is open. A refused Run now, switch or Delete is shown under the schedule's row, not in the workspace-error banner; a "still going" refusal goes away once that run is over. The list shows cadence, provider, folder, next due time and the last run's outcome and detail. The warning about approvals is shown for Provider default, Supervised and Auto-accept edits, since the last can also ask. "Time (local)" and "Minute past" are separate fields; changing Repeat between every N hours and a kind with a clock time carries the minute across (19:14 gives minute 14; minute 14 gives 19:14, or 09:14 with no time to keep the hour from). Every field is checked before saving and a problem is shown in red above the Save button, not in the workspace-error banner; the form stays open until the save is done, so a refusal from the scheduler is shown there too.
- **Caption.** "Started by schedule <title>" with a clock glyph; it is not a link.
- **Clock.** The `Clock` trait owns now, sleeping, the next due time in the local zone and the title stamp. `SystemClock` reads `chrono::Local` at each computation.
- **Event chain.** Queue coordinator → linked-chat watcher → scheduler watcher → window. The scheduler passes every event on unchanged.
- **Tests.** Cadence and daylight-saving rules are unit tests in `crates/domain/src/schedules.rs` with a fixed New York–style zone. The on-time window and step length are unit tests in `crates/application/src/schedules.rs`. `crates/desktop/tests/scheduled_tasks.rs` drives the real scheduler, queue and SQLite store with scripted agents and a hand-moved clock: a run creates a chat and records its outcome, missed runs after a simulated sleep, overlap, one run at a time with a waiting run giving up its place, the deadline (also while waiting), an interrupted run not retried after a restart, retention, the linked-chat refusal, a missing folder, no timer while off or with nothing enabled, and the timing task's one-minute steps.
- **Measurements** (2026-12-09, release build, throwaway database, benchmark playback provider, busy host):
  - Idle footprint, freshly launched and untouched, two rounds each: setting off 74 MB; on with no schedule enabled 74–75 MB; on with one schedule waiting 74 MB. Idle wakeups over 30 seconds were 47–89 in every state, with no pattern by state.
  - `just bench --offline --repeats 5` paired against `main`, 5/5 pairs completed: idle footprint 66.41 MiB on `main` and 66.22 MiB on the branch; work peak 143.70 and 143.97 MiB; after work 82.77 and 80.99 MiB. The report gives no regression verdict on a busy host. The record is `benchmarks/results/20261210T012258.698529Z-a384fcc86b1a.json`.
  - By hand in the app: the setting toggle, creating a schedule, a timed firing (started 13 ms after its due time, completed), the sidebar row, the "Started by schedule" caption, Run now, the last-run line and the Edit form all worked. That trial found the three form problems fixed since: hidden validation messages, the minute field inheriting the clock time, and two runs in one minute sharing a title. Not tried: Delete, the per-schedule switch, the deadline, a run waiting for approval, a real provider process, App Nap and sleep.

## Not in the first pull request

- A launchd job, an instance guard and a headless run.
- Agents creating schedules through the MCP server.
- Notifications.
- Cron syntax.
- Catch-up of missed runs.

## Open questions

These are Christopher's to decide. The first pull request uses the recommendation.

| Question | Recommendation |
| --- | --- |
| Who owns the clock | In-app first; launchd as a second step |
| New chat per run or one reused chat | New chat per run, with retention |
| What happens to old run chats | Delete beyond the last 10 unless the user wrote in them |
| Missed runs | Record as missed, no catch-up, "Run now" in the tab |
| Run deadline | 30 minutes, editable per schedule |
| Linked chats from a scheduled run | Refused |

## Verification

- Scheduler tests with an injected clock: cadence computation, daylight-saving gap and repeat, lateness after a simulated sleep, missed runs, overlap, the deadline, a waiting run releasing its place.
- Queue integration tests in the style of `crates/desktop/tests/linked_chats.rs`, with the scripted agents: a run creates a chat and records its outcome; an interrupted run is not retried after restart; retention deletes the right chats.
- Memory: physical footprint of an idle app with the setting off, on with no schedule, and on with one schedule waiting. The three should match within noise. `just bench` before and after.
- A user doc at `docs/scheduled-tasks.md`.

## Risks

- **Unattended authority.** A fixed permission mode and a prompt that reads web pages or mail is a standing prompt-injection target, with no parent chat to clamp it. The opt-in setting, the per-schedule mode and the deadline are the controls. This is a mitigation, not a fix.
- **Unattended spend.** Every firing is a model turn nobody watches.
- **App Nap is not tested.** macOS may delay timers once the window is closed or hidden, and the app does not opt out. The 60-second step limits the damage but does not remove it.
- **Dark wake is not tested.** A timer may fire with the lid closed and the network down; that run would fail.
- **Chat list growth.** Retention bounds it per schedule, but a chat the user wrote in is kept forever.
