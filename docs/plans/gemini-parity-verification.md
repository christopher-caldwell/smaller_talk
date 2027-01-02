# Gemini parity verification

Use the production conversation service, Antigravity ACP adapter, queue, and SQLite store. Each live test creates and migrates a new database and writes only synthetic data to its temporary project. Tests require explicit opt-in and use the signed-in CLI with Gemini Helium at low thinking. Keep other providers on scripted fixtures unless a separate comparison needs real inference.

## Verification plan

| Slice | Acceptance |
|---|---|
| Catalog and input | Enable Gemini, load its account catalog, select a model and effort, and prove an unavailable sibling cannot stop the selected model. Invoke a project skill by its exact reference and confirm the reply uses its instructions, argument, and attached image. Reject a stale skill reference without sending it. |
| Slash commands and resume | Classify `/compact` as an app command and handle it through the current native session. Confirm compaction, preserve the SQLite transcript and binding, and recall a token after reopening the database. Edit and clear instructions and verify native session replacement. Verify `/usage` reads quota without creating a chat or model turn. Confirm unsupported native commands receive the expected composer feedback. |
| Tool policy | Confirm Plan mode leaves the proposed file untouched. Require one-time review for named scratch-file writes and verify that the allowed file exists and the denied file does not. Repeat through the actual desktop approval card, including shell-command review and Stop while a request is pending. |
| App workflows | Run one disposable schedule and verify the persisted outcome and answer. Start one linked child by MCP and verify its provider, persisted binding, and answer. Confirm provider switching, queue recovery, and retry behavior using the production conversation service. |
| Desktop acceptance | Open an isolated desktop build. Exercise Settings, provider/model selection, skill autocomplete, slash-command feedback, queue controls, and closing/reopening the app. Verify that unsupported operations are withheld or clearly described. |

## Results

- The live project skill returned its instruction marker, argument, and image color. A moved skill was rejected by app validation.
- Reopening SQLite restored the Gemini binding, remembered token, and custom instruction. Updating and clearing instructions each replaced the native session. The display transcript and binding stayed intact during the compaction attempt.
- Antigravity 1.6.7 emitted no explicit checkpoint event over ACP. Its headless CLI emitted a completed checkpoint and a successful result for the same session. Smaller Talk uses that confirmation, and the live test passed after reopening the compacted session and recalling the token.
- The live scheduled run and linked Gemini child both completed and persisted their expected replies in SQLite.
- `/usage` routes through the provider adapter to `agy usage --json`. Antigravity returns quota groups with zero model turns. The command works without model discovery and keeps the result beside the composer.
- The default Antigravity policy allowed an in-workspace write without presenting an approval card. With a project-local review hook, the allowed edit wrote the expected content and the denied edit left no file. After a denial, Antigravity can end the turn without assistant text. The app now finishes that turn without fabricating a reply or discarding its native binding. Plan mode returned a plan and left the proposed file untouched.
- A live shell command appeared on the command approval card with exact command text and executed after approval. Stop ended a separate queued turn while its approval was pending and the target file stayed absent. A live native question persisted the selected answer in SQLite. A scripted-provider test verified that switching between Gemini, Claude, and Codex transfers transcript context and uses a fresh native binding. The native desktop UI and live cross-provider switching and queue recovery remain separate checks.
- An Antigravity 1.6.7 steering probe sent a second prompt during a streamed reply. The first request returned without usage and the second streamed a separate response and reported usage. The adapter still queues follow-ups as separate turns. Before exposing steering, test acknowledgment, transcript ordering, competing requests, and disconnects. Response shortening and multiple explicit skills remain unimplemented.

## Run

After preparing pinned dependencies with `just deps`, run the ignored tests explicitly with `SMALLER_TALK_LIVE_GEMINI=1` and set `SMALLER_TALK_GEMINI_BIN` to the authenticated `agy` executable. The existing live Codex and Claude tests have a separate opt-in.

```sh
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-application --test gemini_live -- --ignored --test-threads=1
```
