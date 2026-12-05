# Run button on shell code blocks

Run a command from a reply and send its output back to the agent, without copying either. The feature is off by default.

## Use

1. Turn on **Settings → Commands → Run button on shell commands**.
2. A **Run** button appears beside Copy on a code block in a reply when the block is marked `bash`, `sh`, `zsh` or `shell` and holds exactly one command. Comment lines are ignored, backslash continuations are joined, and a leading `$ ` is dropped. Blocks over 8 KiB, blocks with several commands, and blocks containing control or text-direction characters are not offered. A reply that is still arriving offers a block only once text follows it.
3. Click **Run**. The command starts at once in a fresh shell, in the chat's folder, on its own pseudo-terminal. One command runs per chat at a time.
4. A panel under the block shows the status and the last 15 lines of output. **Show more** shows up to the last 200 lines. While the command runs, **Yes** and **No** answer a yes-or-no prompt, **Enter** presses Return, and the line beside them sends what you type, or a bare Return if it is empty, when you press Return. When the program reads single keys, as pickers do, **Up** and **Down** appear too; they send the arrow keys in the form the program asked for.
5. When the command exits, its result is sent to the chat as your next message: the command, folder, exit status, duration and output. If the agent is working, it waits in the queue. The transcript shows it as a short **Command result** chip.
6. **Stop** sends Ctrl+C, and after two seconds kills the command's whole process group. A stopped command's result is sent only if you click **Send to chat**. If sending fails, the output stays in the panel and can be sent again. If the agent's turn on a result fails, the result is not put back in the composer.

If the response is shown shortened and the shortened text has no matching block, the running command, with its output and **Stop**, is shown at the end of the response. A finished result you have not sent stays there too.

Closing the chat's tab or pane leaves its command running. While a command runs, the chat cannot be archived or deleted. Quitting Smaller Talk kills every running command. Turning the setting off removes the buttons; running commands finish and can still be stopped.

## What the agent is told

While the setting is on, Smaller Talk adds a short section to the instructions it gives the agent: the user can run a `bash` block with a Run button and gets the output back to it, so each command should go in its own block and need no interaction (IDs and explicit flags, no pickers or pagers), while a plain yes-or-no confirmation stays unless you asked to skip it. It reaches Codex as developer instructions and Claude Code as an appended system prompt, together with your saved [custom instructions](custom-instructions.md). It is not part of those, and does not appear in their settings or preview. The **Instructions** action under a sent message shows it as part of what that turn received.

Because the effective instructions change, turning the setting on or off starts a new agent session, with your saved conversation, at each chat's next message; reasoning and tool state of the old session are not transferred. The same happens once to chats already open under an earlier build with the setting on. With the setting off, instructions and sessions are exactly as without this feature. A retried turn keeps its original saved preferences and follows the setting as it is now.

## Security

A command you run has your full access. The agent's sandbox and approval settings apply only to its own tools. Read a command before you run it: it comes from a model's reply. The command is always taken from the original reply, never from a shortened version of it.

The output is sent to the agent, including any secrets it prints. Whatever you type to a running command appears in the output if the program echoes it, and a password is hidden only when the program turns echo off; the line you type into always shows plain text.

## The shell

The command runs as `$SHELL -c` (`/bin/zsh` if `SHELL` is unset). Its environment is captured once from an interactive login shell, with a ten second limit: at launch if the setting is on, otherwise when you turn it on. With the setting off, no shell is started. This way tools found through your shell startup files are on `PATH`, also when the app is started from the Finder. A command run before the capture finishes waits for it. If the capture fails, the app's own environment is used. Aliases and shell functions are not available, and nothing carries over from one run to the next: `cd` or `export` in one block does not affect another.

## Result message

Output is limited to 32 KiB: the first 8 KiB and the end are kept, cut at line boundaries, with a note of what was omitted. The terminal keeps 5,000 lines of scrollback; when more was printed, the message says that earlier output was not kept. The text is what a terminal would show, so progress lines that rewrite themselves appear once.

## Benchmark

`just bench --commands` runs the scenario on its own. See [Memory benchmark framework](memory-benchmark.md#commands-run-from-replies).

## Limits

- Run state and unsent output are kept in memory only and are lost when the app quits.
- A process that starts its own session leaves the command's process group, and Stop does not reach it.
- Programs that need a full-screen terminal interface are not usable: the panel shows only the last lines, the terminal cannot be resized, and the only keys are those above. There is no Space, Tab or Escape button, so a picker that needs one to mark or leave a choice can only be stopped. A typed line is sent whole, with its Return.
- `console` and `shell-session` blocks are not offered, because they mix commands with output.
