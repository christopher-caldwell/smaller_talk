# Gemini

Smaller Talk connects to Google's installed Antigravity CLI through `agy acp`.

1. [Install Antigravity CLI](https://antigravity.google/docs/getting-started/?tab=cli), then run `agy` in your terminal and finish Google sign-in.
2. In **Settings → Providers & Models**, enable **Gemini** and refresh models. Smaller Talk looks on `PATH` and in `~/.local/bin`. An explicit executable path or `SMALLER_TALK_GEMINI_BIN` can point to another installation.
3. Pick a Gemini model in a chat. Antigravity uses the models and quota for the account signed in to the CLI.

**Available** means Smaller Talk can launch the CLI. Sign-in and model access are checked when opening an Antigravity session. If the CLI rejects your selected model, refresh the picker or choose a different model. Smaller Talk checks the selected model before sending and keeps your selection on an error.

Gemini uses Antigravity's permissions. Plan mode, images, and linked-chat tools depend on the capabilities advertised by the installed CLI. Thinking levels appear when Antigravity reports them for a model. Reopening a chat can validate its saved thinking level against the selected model even when discovery has yet to load that model’s levels. Linked chats and schedule tools require Antigravity’s HTTP MCP capability. Gemini keeps its own native session, and Smaller Talk reopens it when you return to the chat. In-flight steering and response shortening are unavailable.

Smaller Talk runs `/compact` through Antigravity’s headless CLI and reports success only after it confirms a checkpoint for the same session and selected model. Declining an approval can finish a Gemini turn without adding an assistant message.

Submit `/usage` on your Mac or phone to see account quota for the signed-in Antigravity account. Smaller Talk runs `agy usage --json` without opening a chat session or sending a model prompt.
