# Read aloud

Read aloud speaks a completed assistant reply on this Mac, offline, with the Kokoro 82M model
through sherpa-onnx. It is off until you choose to install a model. After Markdown and
pronunciation overrides are applied, loqui-g2p converts English text to phonemes locally.
It uses a neural fallback for unfamiliar words. Emma uses British English and the other
four voices use American English.

## Using it

1. Click the speaker beside Copy on a completed reply. With no model installed, Settings →
   Read Aloud opens. Nothing is downloaded and nothing is queued to read later.
2. In Settings → Read Aloud, click **Download** (about 334 MiB, once, from
   `github.com/k2-fsa/sherpa-onnx`). Installing never speaks; click Read aloud again.
3. One shared player sits above the focused composer: Pause/Resume, ±10 s, a scrubber that
   grows as audio is generated, elapsed and generated time, and Stop. It keeps going through
   chat switches. Starting another reading replaces the first.
4. Settings has the model, speaker (Heart, Bella, Nicole, Michael, Emma), speed, digit-by-digit
   numbers and editable pronunciations. Each has a **Preview**. Choices apply to the next
   reading. While a reading is playing, pause it before previewing; a preview never resumes it
   and leaves a paused position alone.

Only a reply that ended a successful turn is readable, never one still streaming or cut off by a
failure or stop. The displayed text is read, so a shortened answer reads shortened. Fenced code
is announced once as “Code block” and never spoken.

## What is stored and where

- Models live in `speech-models/` beside `chats.sqlite3` (`SMALLER_TALK_DATA_DIR` applies). The
  download streams to a private staging folder, is checked against a pinned SHA-256, listed
  and checked for unsafe paths and links. Only the model, voices, tokens and license
  are extracted, validated and renamed into place. Existing installations still work.
  The upstream archive includes legacy eSpeak data, which the app neither installs nor uses.
  A working install is never overwritten in place. Removing a model deletes only that folder.
- Settings (model id, speaker, speed, number style, your pronunciations) are in the existing
  settings JSON. Text being read, previews and pronunciation drafts are not logged or written
  to files.
- The database records which assistant message ended each successful turn
  (`turns.completed_message_id`, migration 0014). Replies from before this change are readable
  only if they have a saved final answer; others stay unavailable, and nothing is guessed.

## Building

`just deps` also restores the pinned sherpa-onnx 2.0.4 macOS arm64 static libraries and
`c-api.h` into the ignored `vendor/sherpa-onnx/` (checksum-verified, cached under
`.dev/dependency-archives/`). The Swift engine in `crates/speech/swift` is compiled by that
crate's `build.rs` with the Xcode command-line tools. The app bundles the
pronunciation data. The Kokoro voice model stays a separate download.
Other platforms build without the engine and show Read aloud as unavailable.

`cargo run -p smaller-talk-speech --example speak -- DATA_DIR ARCHIVE [say|digits|install]`
is a developer check that installs from an archive already on disk (still checksum-verified)
and speaks a synthetic sample. Tests never download or play a model.

## Limits

Unlike Private Reader, the engine runs in the app process: there is no network-denied sandbox
around it. Speech text never goes to a provider or the downloader. Only the model download uses
the network, through `/usr/bin/curl` over HTTPS.
