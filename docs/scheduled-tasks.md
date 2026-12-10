# Scheduled tasks

Save a prompt with a cadence, and Smaller Talk runs it as a new chat at those times, while the app is open. The feature is off by default.

## Upgrade

The feature adds migration `0011_schedules.sql`. Run `just db-migrate` before starting an existing installation; the app does not migrate on its own.

## Use

1. Turn on **Settings → Scheduled Tasks → Run scheduled tasks**.
2. Click **New schedule** and fill in the form. It has three parts: **What to run** (title and prompt), **When** (repeat and time) and **How** (folder, model, effort, permissions, runs kept and deadline). Repeat, day, folder, model, effort and permissions are chosen from dropdown lists.
   - **Title** names the schedule. Each run's chat is titled with it and the local date and time, such as "Morning summary · Dec 9, 09:00". A second run in the same minute, such as **Run now** right after a timed run, adds " (2)".
   - **Prompt** is the first message of every run.
   - **Repeat** is one of four presets, in local time: every N hours (at a minute past the hour, counted from midnight), daily, weekdays (Monday to Friday) or weekly on one day. There is no cron syntax. Every N hours asks for **Hours between** and **Minute past**; the others ask for **Time (local)** as HH:MM. Changing Repeat keeps the minute you chose.
   - **Folder** is the project whose folder the run works in, or the folder Smaller Talk was launched in.
   - **Model**, **Effort** and **Permissions** are fixed for the schedule. They start from your defaults for new chats.
   - **Keep last runs** (10 by default) and **Deadline** (30 minutes by default) are described below.
3. **Save schedule**. If a field needs correcting, the form says which above the button and stays open. The list shows each schedule's cadence, provider, folder, next due time and its last run's outcome, with **Run now**, **Edit**, **Delete** and an on/off switch. If one of these is refused, such as **Run now** while a run of that schedule is still going, the reason is shown under the schedule.

A run's chat appears in the sidebar like any new chat, with "Started by schedule <title>" above its transcript. You can open it and keep talking in it.

## From a chat

While **Run scheduled tasks** is on, the agent in any chat can manage schedules for you. Ask it in plain words, such as "every weekday at 8:30, summarise yesterday's commits". Linked Chats does not need to be on.

| Tool | What it does |
| --- | --- |
| `list_schedules` | Lists every schedule with its id, prompt, repeat, settings, next run and last outcome. Never asks. |
| `create_schedule` | A new schedule, turned on. |
| `update_schedule` | Changes only what the agent names. |
| `set_schedule_enabled` | Turns a schedule on or off. |
| `delete_schedule` | Deletes a schedule and its run history; its chats stay. |
| `run_schedule_now` | Starts a run now, like **Run now**. |

- **Every change asks you first, in every permission mode, Full access included.** The card shows the title, repeat, prompt, folder, model, permissions and limits, or for a change, each value before and after. Nothing is saved until you approve. If you do not answer within 15 minutes, or the turn ends first, nothing changes and the agent is told so.
- **A new schedule uses the chat's folder and permission mode.** Provider, model and effort default to the chat's; the agent may choose others you can choose. Changing a schedule's model keeps the schedule's own permission mode. Edit permissions in Settings.
- **Not in Plan mode.** Changes are refused there; the agent can include them in its plan.
- **A run's chat can only list schedules.** One firing cannot make or change schedules.
- The agent reads no instructions about this; the tool descriptions say what it needs. Turning the setting on or off adds or removes the tools at the chat's next turn.

## When runs happen

- **Only while the app is open** and the setting is on. Closing every window keeps the app running; quitting it does not.
- **Missed runs are not caught up.** A run that came due while the app was closed or the Mac was asleep is recorded as missed, and the schedule waits for its next time. Use **Run now** if you want it anyway. Runs due while the setting was off are not recorded at all.
- **A run that starts within two minutes of its due time** counts as on time. The scheduler looks at the clock at least once a minute, so a run can start up to a minute late after the Mac wakes.
- **One run is started at a time.** Runs that come due together wait their turn. A run that stops to ask you something gives up its place, so it cannot hold up the others.
- **A schedule never overlaps itself.** If its previous run is still going, the new one is recorded as skipped.
- **Each run has a deadline.** A run still going at its deadline is stopped and recorded as timed out, including one waiting for your answer.
- **Quitting mid-run** records the run as interrupted at the next start. It is not retried, and its chat starts paused like any chat with queued messages.
- **A missing folder or a provider turned off** records a failed run and makes no chat.

### Daylight saving

- A time that does not exist on the day the clocks go forward moves to the next valid minute (02:30 becomes 03:00).
- A time that happens twice on the day the clocks go back runs on its first occurrence only.
- Due times are worked out again at startup and after every run, so a time-zone change takes effect at the next one.

## Run outcomes

| Outcome | Meaning |
| --- | --- |
| Completed | The run's turn finished. |
| Failed | The turn failed, or the run could not start (the detail says why). |
| Stopped | You stopped it. |
| Timed out | It reached its deadline and was stopped. |
| Missed | It came due while the app was closed or the Mac asleep. |
| Interrupted | The app quit while it was going. |
| Skipped | The schedule's previous run was still going, or the setting was turned off before it could start. |

## Old run chats

Each schedule keeps the chats of its last **Keep last runs** runs. When a run finishes, older run chats are deleted, unless you wrote a message in them. A deleted chat's provider session (the Codex thread or Claude session) stays on disk, as with any deleted chat. Deleting a schedule keeps all of its chats.

## Security and cost

- **Every run is a model turn nobody watches**, with the permissions you chose. A prompt that reads web pages, mail or files from others can be steered by what it reads. Choose the narrowest permissions that do the job, and keep the deadline short.
- **Supervised, Provider default and Auto-accept edits can stop for an approval** that nobody sees until you open the chat. The run waits until its deadline and is then stopped. The form says so when you choose one of them.
- **A scheduled run's chat cannot start linked chats or change schedules.** The `start_chat` tool and the schedule tools that change anything are not offered to it and are refused if called, so one firing is one provider process and cannot make more firings.
- **A schedule made from a chat is an approved schedule like any other.** A prompt the agent was steered into writing is still shown in full on the card before it is saved.
- **Each run uses provider quota.**

## Memory

With the setting off, or with no schedule on, nothing runs: the scheduler holds no timer. With a schedule waiting, it holds one timer of at most a minute and a few database rows. A firing draws only the new sidebar row and its activity indicator. The cost is the run itself: each run starts a provider process, as a chat you start does.

## Limits

- There are no notifications.
- macOS App Nap may delay the scheduler while the window is closed or hidden; this is not tested. A run that fires with the lid closed and no network fails.
- A chat you wrote in is never deleted by retention.

The design and how the build differs from it are in [the plan](plans/issue-28-scheduled-tasks.md).
