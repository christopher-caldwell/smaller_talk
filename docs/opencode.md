# OpenCode

Smaller Talk connects to your configured OpenCode 2 CLI through `opencode acp`. The integration is off by default and has been tested with OpenCode 2.7.0.

## Set up

1. Install OpenCode 2 and set up its accounts and models with the CLI itself. Smaller Talk does not read or store keys, sign you in or edit OpenCode's configuration.
2. In **Settings → Providers & Models**, turn on **OpenCode**. The app looks on `PATH`, `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` and `~/.opencode/bin`. `SMALLER_TALK_OPENCODE_BIN` takes precedence.

**Available** means the CLI runs. OpenCode checks account access when you send. Its settings, `AGENTS.md`/`CLAUDE.md` files, plugins and MCP servers apply as usual. Your custom instructions are added for each run.

If you set both `OPENCODE_CONFIG` and `OPENCODE_CONFIG_CONTENT`, move one override into your OpenCode settings. Smaller Talk needs one free override to pass custom instructions, linked chats or Supervised permissions for a turn.

## What differs

- **Models** come from the global configuration. Project-only models are omitted. Smaller Talk checks your model and effort on every send and stops if OpenCode cannot apply them.
- **Images** depend on the selected model. OpenCode reports image support for the whole CLI and may reject an attachment when you send.
- **Permissions** include Provider default, Supervised and Full access. Supervised adds `ask` rules for `shell` and `edit` to that process and refuses to run if the CLI's effective rules still allow them. Approvals you earlier saved in OpenCode with **Always allow** still apply, and other tools follow your configuration. Full access answers each request once. Your `deny` rules still apply.
- **Plan mode**, steering a running turn and response shortening are not available.
- Use `$name` to select one **skill** per message from the `.claude`, `.agents` and OpenCode skill folders. Folders added by the `skills` setting are not listed.
- `/compact` runs OpenCode's compaction. Other text is sent as written, so OpenCode still treats its own `/commands` as commands.

See [OpenCode's ACP documentation](https://opencode.ai/docs/cli/acp/).
