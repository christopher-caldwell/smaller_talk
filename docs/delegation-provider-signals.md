# Delegation: what each provider emits, and how it maps onto the domain

Stages 2 and 3 of the delegation plan. Stage 1 is `crates/domain/src/delegation.rs`
(`Delegation`, `DelegationChange`, `ChatDelegations`). This document records what Claude Code
and Codex actually send when the chat's agent hands work to another agent, and maps that onto
the domain. Cursor is out of scope.

Every claim cites either a captured frame or a generated/embedded schema:

- **Fixtures** (captured live 2026-12-05, trimmed and redacted; paths become `/workspace`,
  `/tmp/claude-tasks`, `/home/user`; thinking signatures, tool-input deltas, rate-limit, MCP
  start-up, moderation and account frames removed):
  - `crates/infrastructure/tests/fixtures/delegation/claude-foreground.jsonl` (`F:n` = line n)
  - `crates/infrastructure/tests/fixtures/delegation/claude-background.jsonl` (`B:n`)
  - `crates/infrastructure/tests/fixtures/delegation/codex-subagent.jsonl` (`C:n`)
  - `crates/infrastructure/tests/fixtures/delegation/codex-subagent-thread-read.jsonl` (`T:1`,
    a `thread/read` of the spawned thread after the run)
  - `crates/infrastructure/tests/fixtures/delegation/claude-background-two.jsonl` (`B2:n`,
    two background runs in one turn; captured for stage 4, see below)
- **Codex schema**: `codex app-server generate-json-schema` from codex-cli 0.172.0
  (`codex_app_server_protocol.v2.schemas.json`, definitions named below as `schema:Name`).
- **Claude schema**: the zod schemas embedded in the Claude Code 2.1.333 binary
  (`strings` of `~/.local/share/claude/versions/2.1.333`), cited as `cli-schema:<frame>`.

## Stage 1 decisions

**(a) Nested delegation is flattened.** A delegate that delegates adds another run to the
chat's one list, in start order; there is no parent link. Reasons: the product question is
"what work did my chat hand off, and what came back", and a grandchild run answers it as well
as a child does; both providers do expose depth (Claude `task_started.spawn_depth`, captured as
`1` at F:7 and B:8, and `parent_task_id`, cli-schema only; Codex `agentPath` `/root/<name>` at
C:25 and `source.subAgent.thread_spawn.depth` `1` at T:1), so a parent link could be added later
as an optional field without changing what exists. Nothing nested was captured live, so
flattening also avoids designing a tree from schema text alone.

**(b) Only the report is part of the concept, not the delegate's intermediate text.** The
delegate's own words before its report are how it worked, not what it handed back, and the two
providers expose them unevenly: Claude sent a child narration line in the background run (B:29)
but no child text at all in the foreground run (F:12 is the child's only assistant frame, a tool
call); Codex streams the child's text as deltas tagged with the child's thread id (C:35-39).
Adapters must therefore keep that text out of the main reply (see the Claude leak below) and
drop it; the domain only receives the report through `Finished`.

Other choices made while writing the reducer, driven by stage 2:

- `Finished` may arrive more than once and later ones fill in the report. Needed for Claude's
  foreground run: `task_notification` (F:15) says it ended, but its `summary` is not flagged as
  the report; the report comes in the following `tool_result` (F:16).
- `ModelResolved` applies even after the run finished. Needed for Claude: the resolved model is
  in the `tool_result` that follows the end (F:16 `tool_use_result.resolvedModel`).
- Each run keeps its own anchor (the turn that started it), because a background run finishes
  during a later turn (Claude B:40 arrives after the main `result` at B:30, inside an
  unsolicited follow-up turn B:42-51).
- Usage is named `tokens`, `tool_calls`, `duration_ms`. The plan said `tool_uses`; renamed
  because `tool_use` is Claude vocabulary.

## Codex (codex-cli 0.172.0, `codex app-server --stdio`)

### Is a flag or config needed?

No. `codex features list` reports `multi_agent  deprecated  true` and
`multi_agent_v2  stable  false`; with no `features` entries in `~/.codex/config.toml`, a plain
`initialize` (`experimentalApi: true`) → `thread/start` → `turn/start` session spawned a
sub-agent when the prompt asked for one (C:25). A second run with
`codex app-server --disable multi_agent_v2 --stdio` produced the same item types
(`subAgentActivity` + `collabAgentToolCall` `tool: "wait"`); it is not saved as a fixture. The
`MultiAgentMode` type exists in the schema (`explicitRequestOnly | proactive | {custom}`) but is
not a `TurnStartParams` property in 0.172.

### Schema shapes

- `schema:SubAgentActivityThreadItem` — `{type:"subAgentActivity", id, kind, agentThreadId,
  agentPath, model?, reasoningEffort?}`, `kind` ∈ `schema:SubAgentActivityKind`
  = `started | interacted | interrupted | completed`. `model`: "Resolved model at sub-agent
  creation; absent from older records and other activities."
- `schema:CollabAgentToolCallThreadItem` — `{type:"collabAgentToolCall", id, tool, status,
  senderThreadId, receiverThreadIds[], prompt?, model?, reasoningEffort?,
  agentsStates{threadId → {status, message?}}}`; `tool` ∈ `spawnAgent | sendInput |
  resumeAgent | wait | closeAgent | sendMessage | followupTask | interruptAgent | listAgents`;
  `status` ∈ `inProgress | completed | failed | interrupted`; `CollabAgentStatus` ∈
  `pendingInit | running | interrupted | completed | errored | shutdown | notFound`.
- `schema:Thread` — `parentThreadId?` ("only set if this thread is a subagent"),
  `agentNickname?`, `agentRole?`, `model?`, `source` (`schema:SessionSource`, whose
  `subAgent.thread_spawn` has `parent_thread_id, depth, agent_path?, agent_nickname?,
  agent_role?`).
- `schema:ThreadTokenUsageUpdatedNotification` — `{threadId, turnId, tokenUsage:{total, last,
  modelContextWindow?}}`, each breakdown with `totalTokens, inputTokens, cachedInputTokens,
  outputTokens, reasoningOutputTokens`.
- `schema:Turn` — `status` (`completed | interrupted | failed | inProgress`), `error?`,
  `startedAt?`, `completedAt?`, `durationMs?`, `rootTurnId?` ("ID of the first turn in the
  chain of work that led to this turn").

### What a delegated turn looked like (C)

1. Parent `item/started`/`item/completed` `subAgentActivity` `kind:"started"` (C:25-26):
   `agentThreadId` = the new thread, `agentPath: "/root/read_first_line"` (a model-chosen
   name), `model: "gpt-6.2-sol"`, `reasoningEffort: "low"`, `id` = the call id.
2. No `thread/started` is sent for the new thread. Its frames arrive on the same connection
   with its own `threadId`: `thread/status/changed` (C:28-29), `turn/started` whose
   `turn.rootTurnId` equals the parent's turn id (C:30), its items (`commandExecution` C:32-33,
   `agentMessage` with `phase:"final_answer"`, `text:"alpha line one"` C:35-39) and
   `thread/tokenUsage/updated` (C:34 total 23546, C:40 total 47158).
3. Parent `collabAgentToolCall` `tool:"wait"` (C:31, C:45) with `receiverThreadIds: []` and
   `agentsStates: {}` — it carries no status or message for the child in this run. No
   `tool:"spawnAgent"` item appeared; its `prompt`/`agentsStates.message` fields were never
   populated in a capture (schema only).
4. Child `turn/completed` (C:43): `status:"completed"`, `durationMs: 7127`, and `turn.items`
   (`itemsView:"summary"`) containing the final `agentMessage` "alpha line one".
5. Parent `subAgentActivity` `kind:"completed"` (C:41, C:44), same `agentThreadId` and
   `agentPath`, `model: null`, `id: "subagent-completed-<child turn id>"`. It carries no report.
6. A later `thread/read` of the child thread (T:1): `parentThreadId` = parent, `agentNickname:
   "Anscombe"`, `agentRole: null`, `model`, `threadSource:"subagent"`,
   `source.subAgent.thread_spawn{depth:1, agent_path:"/root/read_first_line"}`. The prompt the
   parent sent is not among the child turn's items (forked context).

**Today's adapter drops all of step 2 and 4**: `crates/infrastructure/src/codex.rs` ~398-408
skips every frame whose `params.threadId` is not the chat's thread. That is why no child text
leaks into Codex replies, and also why the report and usage are currently unreachable.

Not captured for Codex: a failed or interrupted child (`kind:"interrupted"`, child
`turn.status:"failed"`), a child the parent does not wait for, nesting, and `spawnAgent`
collab items.

## Claude Code (2.1.333, the app's flags)

Captured with `claude --input-format stream-json --output-format stream-json --verbose
--include-partial-messages --replay-user-messages --permission-prompt-tool stdio` (as in
`crates/infrastructure/src/claude.rs` ~170-180) plus `--model haiku --allowedTools
Read,Agent,Task,Glob,Grep` to keep it cheap and prompt-free, in a scratch folder, with a clean
environment (HOME/PATH/USER/SHELL/TMPDIR only).

### Schema shapes (cli-schema)

- Agent tool input: `description` (string), `prompt` (string), `subagent_type?`, `model?`
  (enum of aliases), `effort?`, `run_in_background?` ("Agents run in the background by
  default").
- `task_started`: `task_id, run_id?, tool_use_id?, description, subagent_type?,
  is_backgrounded?, awaited?, spawn_depth?, parent_task_id?, task_type?, prompt?`.
- `task_progress`: `task_id, tool_use_id?, description, subagent_type?, usage{total_tokens,
  tool_uses, duration_ms}` (required), `last_tool_name?, summary?`.
- `task_updated`: `patch{status? ∈ pending|running|completed|failed|killed|paused,
  description?, end_time?, error?, is_backgrounded?, ...}`.
- `task_notification`: `task_id, tool_use_id?, status ∈ completed|failed|stopped, reason?,
  output_file, summary, summary_is_report?, usage?{total_tokens, tool_uses, duration_ms},
  handback?, handback_report?, waiting_on_agents?`. `summary_is_report`: "`summary` is the
  report of a subagent that nothing waits for ... show it as the report ... Absent otherwise:
  the summary can be a description or an interim text ... or, under `handback`, the report is
  in `handback_report`. Always absent for a subagent whose owner is in auto mode." There is
  **no `result` field** in this schema; the earlier research note that listed one was wrong.

### Foreground run (F)

- F:5 main `assistant` `tool_use` `name:"Agent"`, input `{description:"Read hello.txt first
  line", subagent_type, run_in_background:false, prompt}` (no `model` given).
- F:7 `system/task_started`: `tool_use_id` = the Agent call, `description`,
  `is_backgrounded:false`, `spawn_depth:1`, `prompt`.
- F:9, F:12, F:13 child frames with `parent_tool_use_id` = the Agent call; F:12 has
  `message.model: "claude-haiku-5-5"`.
- F:11 `task_progress` `usage{total_tokens:24923, tool_uses:1, duration_ms:970}`,
  `description:"Reading hello.txt"`.
- F:14 `task_updated` `patch{status:"completed", end_time}`.
- F:15 `task_notification` `status:"completed"`, `summary:"alpha line one"` (no
  `summary_is_report`), `usage{total_tokens:27527, tool_uses:1, duration_ms:1533}`,
  `output_file` (a path).
- F:16 main `user` `tool_result` for the Agent call. `message.content[0].text` wraps the report
  in harness framing ("[Subagent hand-back] ..." plus an `agentId`/`<usage>` trailer). The
  top-level `tool_use_result` is structured: `status:"completed"`, `content:[{harness note},
  {text:"alpha line one"}]` with `harnessNoteCount:1, harnessTailCount:0`, `resolvedModel:
  "claude-haiku-5-5"`, `totalTokens:27527, totalToolUseCount:1, totalDurationMs:1535`.

### Background run (B)

- B:5 Agent input `{..., run_in_background:true, model:"haiku"}`.
- B:7 `background_tasks_changed`, B:8 `task_started` `is_backgrounded:true, spawn_depth:1`.
- B:9 the Agent `tool_result` arrives at once: `tool_use_result{isAsync:true,
  status:"async_launched", resolvedModel:"claude-haiku-5-5", outputFile, ...}`; its text says
  the agent is running.
- B:19, B:29, B:31-38 child frames, all `parent_tool_use_id` = the Agent call. B:29 is child
  **text**: "I'll read hello.txt and other.txt from the working directory." B:38 is the child's
  final text.
- B:30 main `result` — the main turn ends while the child still runs.
- B:32, B:35 `task_progress` usage; B:39 `task_updated` completed.
- B:40 `task_notification` `status:"completed"`, `summary:"alpha line one\ngamma line
  one\nDONE"`, `summary_is_report:true`, `usage{total_tokens:26245, tool_uses:2,
  duration_ms:2807}`.
- B:42-51 Claude starts a follow-up turn by itself (`system/init`, main text, `result`) with no
  user message from the client.

### Two background runs in one turn (B2, stage 4)

Captured the same way as B, with a prompt asking for two background `Agent` calls in one
message and for each report to be relayed when it arrives.

- B2:1 `system/init`, B2:5 and B2:11 two `Agent` calls, B2:8 and B2:14 their `task_started`
  (`is_backgrounded:true`), B2:10 and B2:15 their `async_launched` results.
- B2:43 the first run's `task_notification` (`summary_is_report:true`, "alpha line one")
  arrives **before** the main turn's `result` (B2:53), while the main turn's last text was being
  written; Claude still treats it as owed and answers it in a follow-up.
- B2:54 `system/init` starts follow-up 1 with no user message. During it, B2:57 the second
  run's `task_notification` ("gamma line one") arrives; B2:61-73 follow-up 1 relays the first
  report and says the other has not reported; B2:77 its `result`.
- B2:78 `system/init` starts follow-up 2; B2:82 relays "gamma line one"; B2:86 its `result`.
  Nothing follows.
- No `user` frame is replayed for a follow-up; each is announced only by `system/init` and
  closed by its own `result`. Child text appears again as whole `assistant` frames with a
  `parent_tool_use_id` (B2:36, B2:41), before the main `result`.

**Finding: one follow-up turn per background run's end that the running turn did not take
in** — not one per turn and not one for all runs. A follow-up's `system/init` takes in every
end reported before it; an end reported during a follow-up starts the next one.

**Turn-end rule used by the adapter** (`crates/infrastructure/src/claude/delegation.rs`,
`TurnRuns`; revised after E and T below): once the turn's own `result`s are in, the turn ends
at a `result` only when no run started in it is still running **and** no follow-up is owed.
Each end (`task_notification`) of a run the main conversation backgrounded
(`task_started.is_backgrounded` or a result with `tool_use_result.isAsync`) owes one
follow-up; an end the running turn takes in (T) pays it, and so does each follow-up's
`result` (one with `origin.kind:"task-notification"`, or, without that field, one answering
no written message while the turn waits). A `system/init` that does not start a written
message's turn (see S below) starts a follow-up, whose text joins the same reply after a
paragraph break. This ends B at B:51, B2 at B2:86, F at F:30, X at X:29, S at S:140, E at
E:134 and T at T:64 (unit-tested against the fixtures).

Not captured: an end that the turn takes in itself (the run ends while the main agent is still
calling tools), which would leave the flag set with no follow-up coming. The adapter therefore
waits at most 5 seconds for the `system/init` once nothing is running; in every capture the
follow-up's `system/init` came within 100 ms of the preceding `result`.

### A call that launches no run (X, stage 4 review)

Captured with an `Agent` call whose `subagent_type` names no agent
(`tests/fixtures/delegation/claude-agent-failed.jsonl`).

- X:7 the `Agent` call. No `task_started`, `task_*` or `background_tasks_changed` follows.
- X:9 its `tool_result` has `is_error:true` and plain-string `content` ("Agent type
  'no-such-agent-type' not found. Available agents: ..."); the top-level `tool_use_result` is
  a string ("Error: ..."), not an object, so there is no `agentId` or `status`.
- X:25 main text, X:29 `result`.

The adapter reads an error `tool_result` answering a known `Agent` call as `Finished`
`Failed`, with the error text (any `<tool_use_error>` wrapper removed) as the report, so the
run is not left running and cannot hold the turn open. A refused permission was **not**
captured; it is assumed to answer the same way (an error `tool_result`, which is also what
other tools' blocked calls look like, e.g. S:35).

### Writing a message while a background run goes (S, stage 4 review)

Captured by writing a second user message (with a `uuid`) 0.5 s after the turn's `result`,
while a background run was sleeping (`claude-steer-background.jsonl`).

- Every message written with a `uuid` gets `command_lifecycle` frames keyed by
  `command_uuid`: `queued`, `started`, `completed`. S:1-2 the first message's `queued` and
  `started` come before its `system/init` (S:3); its `completed` (S:32) comes only **after**
  its `result` (S:31). A follow-up turn has no lifecycle at all.
- S:39-40 the written message's `queued`/`started`, S:41 its own `system/init`, S:42 its
  replay, S:45 its text ("4"), S:50 its `result`, S:51 `completed`. Claude answered it in a
  turn of its own, before the run's end was reported.
- S:56-67 the run starts its own background shell work (`task_started` `task_type:"local_bash"`,
  `owned_by_subagent:true`), listed in `background_tasks_changed` with `parent_task_id` set.
- S:72 the run's `task_notification` (`completed`, no `summary_is_report`): interim. S:74
  follow-up 1 relays it, S:115 its `result` — while the run's shell work is still listed (S:73).
- S:117-122 that work ends; S:120 the **same** `Agent` call gets a second `task_started`
  (new run id): the run woke again. S:127 its final notification (`summary_is_report:true`,
  "alpha line one"), S:128 the list is empty, S:129 follow-up 2, S:140 its `result`.

A message written **mid-turn** (captured separately, not kept as a fixture) joins the turn
that is running: its `queued` arrives at once, its replay and `started` mid-turn, and a single
`result` answers both messages, followed by both `completed`s.

**Rules taken from S and the mid-turn capture** (`claude/inputs.rs`, `claude/delegation.rs`):

- A `result` answers exactly the written messages that have `started` and not yet finished;
  a `result` answering none closes a turn Claude started by itself. Without lifecycle frames
  (older CLIs, the protocol fakes) each written message is still assumed to get one `result`.
- While the turn waits for runs, a `system/init` is a follow-up only when no written message
  has `started`; otherwise it is that message's turn and shows as its own message.
- Runs (and work they started: `task_type:"local_agent"` or a `parent_task_id`) still listed
  by the latest `background_tasks_changed` keep the turn open, even after an interim end.
  Shell tasks of the main conversation's own do not. `task_started` for a non-agent task is
  not a run.

So S ends at S:140. With the earlier rule (one `result` per written message, every
`system/init` a follow-up) the mid-turn case would wait for a second `result` that never
comes, and a message still queued when the last follow-up ends would be left unread.

Not captured: whether Claude, given a message while a follow-up turn is running, joins it to
that turn or queues it (both are handled by the rules above; the test for the queued order is
built from S's frames); and whether a message's own turn takes in a run's end, so that no
follow-up comes for it (the adapter waits at most 5 seconds for one, as above). An interim
end is shown as completed; a run that wakes again is not reopened, and its later report
replaces the interim one.

### Ends queued before the turn's result (E), and ends taken in (T) — stage 4 review

A live run of the app ended a turn one follow-up early: both background runs ended before the
main `result`, Claude ran an empty follow-up and then a real one, and the adapter (which kept a
single "owed" flag, cleared by the first `system/init`) stopped after the empty one. The real
follow-up's frames were left in the parked process and read by the next turn as its reply.
Reproduced with two background `Agent` calls and a long final message
(`claude-background-ends-before-result.jsonl`):

- E:33 and E:38 both runs' `task_notification`s (`summary_is_report:true`), while the main
  agent was still writing; E:117 the main `result` (`num_turns` 3,
  `user_message_uuids:[<the message>]`); E:118 the message's lifecycle `completed`.
- E:119 `system/init`, E:120 `result` with `num_turns:0`, `stop_reason:null`, empty `result`,
  `origin:{kind:"task-notification"}`, about 10 ms later: a follow-up with nothing left to do.
- E:121 `system/init`, E:130 text relaying **both** reports, E:134 `result` (`num_turns` 1,
  same `origin` kind). Nothing follows.

So queued ends still get one follow-up turn each; the first one delivers all of them and the
rest end at once. Every follow-up `result` captured (B2, S, E) carries
`origin.kind:"task-notification"`, and a `result` answering messages lists them in
`user_message_uuids` (also on that turn's `system/init`); the fixtures from before this review
were trimmed without those fields, so the adapter still works without them.

With a turn still calling tools when the ends arrive (`claude-background-taken-in.jsonl`), the
turn takes them in instead: T:33 and T:42 the `task_notification`s, then T:47 and T:48 `user`
frames (`isReplay:true`, `origin.kind:"task-notification"`, string content
`<task-notification>…<tool-use-id>…</tool-use-id>…`) inside the turn, T:60 the text relaying
both, T:64 the only `result`. No follow-up comes, so these frames pay the owed follow-ups and
the turn ends at once instead of after the 5-second wait.

Not captured: whether the empty follow-up always comes when more than one end is queued, or
only sometimes. Counting per end handles both: if fewer follow-ups come than counted, the
turn ends after the 5-second wait for one that never starts.

**Frames from before the turn's message.** A process parked between turns keeps writing
(a late follow-up, for example). A turn on a reused process therefore reads nothing as its own
until Claude acknowledges its message, by a `command_lifecycle` frame for its `uuid` or by
replaying it; earlier frames are skipped (`earlier_frame_skipped` diagnostic), except
permission and question requests, which still need an answer. A turn Claude starts by itself
while parked is shown before that can happen: the stdout reader sees its `system/init` and
the chat queues a follow-up entry, whose turn writes nothing and reads that turn as its reply
(`claude/session.rs`, `follow_ups.rs`). With an older CLI that reports
no lifecycles, the turn's own `system/init` comes before the replay and is skipped too.

### Answers to the two open questions

- **Do child `stream_event` frames arrive?** No. Every `stream_event` in both captures has
  `parent_tool_use_id: null` (42 in the foreground run, 48 in the background run, before
  trimming). Child output arrives only as whole `assistant`/`user` frames with a non-null
  `parent_tool_use_id` (F:9-13, B:19-38).
- **Does child text leak into the main reply?** Yes, whenever a child `assistant` frame with a
  text block arrives while the adapter is reading the turn. `claude.rs` ~496-507 sends every
  text block of an `assistant` frame whose `message.id` is not in `streamed_ids` as
  `TextDelta`, without looking at `parent_tool_use_id`; child messages never had a
  `message_start` stream event, so their ids are never in `streamed_ids`. B:29 arrives before
  the main `result` (B:30), so "I'll read hello.txt and other.txt from the working directory."
  would be appended to the main reply, and `application/src/lib.rs` ~1327 stores the
  accumulated text as the assistant message body. The foreground run happened not to leak
  because its child wrote no text before its tool call and its final text was not emitted as
  a frame. Child frames after the main `result` (B:31-41) are not read today because the
  adapter stops at `result` (`claude.rs` ~539-577).

Not captured for Claude: a failed or stopped run, a nested run (`spawn_depth` 2,
`parent_task_id`), a run under auto permission mode (where `summary_is_report` is "always
absent"), and the `handback` / `handback_report` path.

## Stage 3 — mapping

Domain change → provider source. "live" = arrives while the run is going; "schema" = present
in the schema but not seen in a capture; "unverified" = not captured and not settled by the
schema.

| Domain field / change | Claude Code | Codex |
|---|---|---|
| `id` | Agent call id: `assistant.message.content[].id` where `name:"Agent"` (F:5, B:5); the same value is `task_started.tool_use_id` (F:7, B:8) and `task_notification.tool_use_id` (F:15, B:40), and child frames' `parent_tool_use_id` | `subAgentActivity.agentThreadId` (C:25, C:41); the same value is the `threadId` of all the delegate's own frames (C:28-43) |
| `label` (**required**) | Agent input `description` (F:5 "Read hello.txt first line", B:5) or `task_started.description` (F:7, B:8) | Last segment of `subAgentActivity.agentPath` (C:25 `/root/read_first_line` → "read_first_line"); a human nickname (`agentNickname` "Anscombe") exists only via `thread/read` (T:1), not live |
| `model` at start (wanted) | Agent input `model` alias when given (B:5 `"haiku"`); absent when not asked (F:5) | `subAgentActivity` `kind:"started"` `.model` (C:25 `"gpt-6.2-sol"`), described as the resolved model |
| `ModelResolved` (wanted) | `tool_use_result.resolvedModel` on the Agent `tool_result` (F:16 after the end; B:9 at launch); also child `assistant.message.model` (F:12, B:19) | Same as `model` at start (already resolved, C:25); also `Thread.model` via `thread/read` (T:1) |
| `status` Running (**required**) | `task_started` (F:7, B:8) | `subAgentActivity` `kind:"started"` (C:25) |
| `status` Completed (**required**) | `task_notification.status:"completed"` (F:15, B:40); also `task_updated.patch.status` (F:14, B:39) | `subAgentActivity` `kind:"completed"` (C:41/44) and the delegate's `turn/completed` `turn.status:"completed"` (C:43) |
| `status` Failed (**required**) | An error `tool_result` answering the `Agent` call before any run started (X:9, live); `task_notification.status:"failed"` — schema; unverified live | Delegate's `turn/completed` `turn.status:"failed"` with `turn.error.message` — schema; unverified live |
| `status` Stopped (**required**) | `task_notification.status:"stopped"` — schema; unverified live | `subAgentActivity` `kind:"interrupted"` or delegate `turn.status:"interrupted"` — schema; unverified live |
| `report` on completion (**required**) | Foreground: `tool_use_result.content` text blocks after the first `harnessNoteCount`, before the last `harnessTailCount` (F:16 → "alpha line one"). Background: `task_notification.summary` when `summary_is_report:true` (B:40). Background under auto mode or with `handback`: unverified (schema points to `handback_report`) | Delegate's final `agentMessage` (`phase:"final_answer"`) `item/completed.item.text` (C:39), also in its `turn/completed.turn.items` (C:43); never on the parent's `subAgentActivity` item |
| `usage.tokens` (wanted) | `task_progress.usage.total_tokens` live (F:11, B:32/35); final `task_notification.usage.total_tokens` (F:15, B:40) | Delegate's `thread/tokenUsage/updated.tokenUsage.total.totalTokens` live (C:34, C:40) |
| `usage.tool_calls` (wanted) | `task_progress.usage.tool_uses` live (F:11, B:32/35); final `task_notification.usage.tool_uses` (F:15, B:40) | Not available as a field (would have to be counted from the delegate's tool items, e.g. `commandExecution` C:32-33) |
| `usage.duration_ms` (wanted) | `task_progress.usage.duration_ms` live (F:11); final `task_notification.usage.duration_ms` (F:15, B:40) | Delegate's `turn/completed.turn.durationMs` at the end (C:43 `7127`); not live |
| `anchor` | Not from the provider: the application's current turn when `Started` arrives | Not from the provider: the application's current turn when `Started` arrives |

### Gate result: **PASS**

Both providers supply every required field from a live frame in the captured success path:
`label` (Claude `description`, Codex `agentPath`), `status` Running/Completed (both), and
`report` as plain text (Claude `tool_use_result.content` / `task_notification.summary` with
`summary_is_report`; Codex the delegate's final `agentMessage`). Neither report is only a file
path: Claude's `output_file` exists but is not needed. `model` is available from both; `usage`
is complete for Claude and partial for Codex (`tool_calls` not available, `duration_ms` only at
the end), which stays `None` as planned.

Caveats that do not fail the gate but must shape the adapter plan:

1. **Unverified failure/stop paths** for both providers (schema only), and Claude's report
   location under auto permission mode or `handback` (`summary_is_report` absent; schema says
   `handback_report`).
2. **Claude leaks delegate text into the main reply today** (above); the adapter must filter
   `assistant` frames with a non-null `parent_tool_use_id` independent of this feature.
3. **Claude background runs finish after the turn's `result`** (B:30 → B:40) and trigger a
   follow-up turn by themselves (B:42-51). Today's adapter stops reading at `result`, so the
   `Finished` change would be lost unless the process is read between turns.
4. **Codex delegate frames are dropped today** by the thread filter in `codex.rs`; the adapter
   must route frames whose `threadId` is a known `agentThreadId` to the delegation instead of
   skipping them, and keep their text out of the reply.
5. Codex's label is a model-chosen snake_case name, less readable than Claude's description;
   presenting it nicely is an adapter/UI concern, not a domain change.

No domain change beyond those noted in "Stage 1 decisions" was needed; those were made in
`crates/domain/src/delegation.rs` before this document was written.

## Stage 4 — where the adapters stand

The "today" notes above describe the adapters before stage 4. Since then:

- Claude: `claude/delegation.rs` maps frames per the stage-3 table; `assistant` frames with a
  non-null `parent_tool_use_id` no longer add text to the reply (nor fail the turn on their
  `error`); the turn stays open for its runs and follow-ups per the rule under "Two background
  runs in one turn".
- Codex: `codex/delegation.rs` routes a known sub-agent thread's frames before the thread
  filter (usage, final message, `turn/completed`) and drops the rest of them, so its text still
  never reaches the reply. The label is humanized (`/root/read_first_line` → "Read first line").
  A sub-agent's own approval or question requests are dropped too, as they were before; none
  was captured.
- Both: when a turn ends for any reason the application marks runs still running as stopped,
  and the next turn does the same for runs a quit app left running.
