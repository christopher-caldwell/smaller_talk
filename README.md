# Smaller Talk

Smaller Talk is a native macOS chat app for Codex, Claude Code, OpenCode and Gemini. Organize chats by project, work in split panes, and switch providers while keeping your conversation history on your Mac.

## Install on Mac

1. Set up Codex CLI, Claude Code, [OpenCode](docs/opencode.md), or [Gemini](docs/gemini.md).
2. [Download the latest Apple Silicon DMG](https://github.com/christopher-caldwell/smaller_talk/releases/latest). Open it, drag **Smaller Talk** to **Applications**, then eject the disk image.
3. Open **Smaller Talk** and choose **Set Up**. If the app can’t find your CLI, [set its path in Settings](docs/settings-git-response-display.md#settings-and-models).

The app is ad-hoc signed and hasn’t been notarized by Apple. If macOS blocks it, follow [Apple’s instructions](https://support.apple.com/en-us/102445) only if you trust the download.

## Update

[Back up your chats](docs/chat-workspace.md#local-data) first. Updates are manual. Choose **Smaller Talk → Check for Updates…**, then **Install and Restart**. If prompted, choose **Update Database**.

## Guides

- [Read chats on your iPhone](docs/mobile-setup.md) · Requires a Mac build with **Settings → Mobile Access**. Off by default.
- [Chat workspace](docs/chat-workspace.md) · [Settings and Git review](docs/settings-git-response-display.md) · [Scheduled tasks](docs/scheduled-tasks.md)
- [Linked chats and chat history](docs/linked-chats.md)
- [Browser](docs/browser.md) · [Run shell commands](docs/run-code-blocks.md) · [Read aloud](docs/read-aloud.md)
- [Local extensions and their trust boundaries](docs/extensions.md) · [OpenCode (optional, off by default)](docs/opencode.md)
- [Build from source](docs/development.md) · [Publish a release](docs/releases.md)
