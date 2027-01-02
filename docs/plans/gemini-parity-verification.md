# Gemini parity verification

Use the production conversation service, Antigravity ACP adapter, queue, and SQLite store. Each live test creates and migrates a new database and writes only synthetic data to its temporary project. Tests require explicit opt-in and use the signed-in CLI with Gemini Helium at low thinking. Keep other providers on scripted fixtures unless a separate comparison needs real inference.

## Verification plan

| Slice | Acceptance |
|---|---|
| Catalog and input | Enable Gemini, load its account catalog, select a model and effort, and prove an unavailable sibling cannot stop the selected model. Invoke a project skill by its exact reference and confirm the reply uses its instructions, argument, and attached image. Reject a stale skill reference without sending it. |
| Slash commands and resume | Classify `/compact` as an app command and handle it through the current native session. Confirm compaction, preserve the SQLite transcript and binding, and recall a token after reopening the database. Edit and clear instructions and verify native session replacement. Confirm unsupported native commands receive the expected composer feedback. |
| Tool policy | Confirm Plan mode leaves the proposed file untouched. Require one-time review for named scratch-file writes and verify that the allowed file exists and the denied file does not. Repeat through the actual desktop approval card, including shell-command review and Stop while a request is pending. |
| App workflows | Run one disposable schedule and verify the persisted outcome and answer. Start one linked child by MCP and verify its provider, persisted binding, and answer. Confirm provider switching, queue recovery, and retry behavior using the production conversation service. |
| Desktop acceptance | Open an isolated desktop build. Exercise Settings, provider/model selection, skill autocomplete, slash-command feedback, queue controls, and closing/reopening the app. Verify that unsupported operations are withheld or clearly described. |

## Results

- The live project skill returned its instruction marker, argument, and image color. A moved skill was rejected by app validation.
- Reopening SQLite restored the Gemini binding, remembered token, and custom instruction. Updating and clearing instructions each replaced the native session. The display transcript and binding stayed intact during the compaction attempt.
- Antigravity 1.6.7 answered `/compact` with `end_turn` and usage updates. It emitted no explicit compaction completion update in the captured exchange, so Smaller Talk reported an unconfirmed operation. Keep the completion assertion in the live test.
- The live scheduled run and linked Gemini child both completed and persisted their expected replies in SQLite.
- The default Antigravity policy allowed an in-workspace write without presenting an approval card. With a project-local review hook, the allowed edit wrote the expected content and the denied edit left no file. The provider ended the denied turn without assistant text, which the conversation service surfaced as an empty response. Plan mode returned a plan and left the proposed file untouched.
- A live shell command presented a review card. Stop ended the queued turn while the card was pending and the target file stayed absent. The native desktop UI, shell command execution after approval, queue recovery, and cross-provider switching still have separate acceptance checks. In-flight steering, response shortening, and multiple explicit skills need implementation work for full parity.

## Run

After preparing pinned dependencies with `just deps`, run the ignored tests explicitly with `SMALLER_TALK_LIVE_GEMINI=1` and set `SMALLER_TALK_GEMINI_BIN` to the authenticated `agy` executable. The existing live Codex and Claude tests have a separate opt-in.

```sh
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-application --test gemini_live -- --ignored --test-threads=1
```
