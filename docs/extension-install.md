# Installing extensions from the composer

[Choosing a surface](extensions.md) · [Panels](local-panel.md) · [Chat extensions](chat-extension.md)

| Command | What it does |
| --- | --- |
| `/extension install [folder]` | Review a local package. Without a path, pick a folder. |
| `/extension install https://github.com/owner/repo` | Download the latest public release's signed package and open the same review. |
| `/extension` or `/extension list` | Installed and manual extensions, with startup problems. Enable or disable managed ones. |
| `/extension update <id>` | Install again from the saved source with the saved settings and chat. |
| `/extension uninstall <id>` | Remove the panel and chat helper. Chats, settings, sources, tools and their data stay. |

Send the command on its own line without attachments, skills, attached context or annotations. No model or shell is involved. The review copies or downloads the package and runs nothing in it. Changes apply the next time you open the app. A running helper continues until you quit.

Check what the extension does and where it can post. If you trust it, choose **Install**, then quit and reopen Smaller Talk. Open a panel from **Pane layout**. Extensions run as your user and can change files on your Mac.

Smaller Talk looks for required programs automatically. Use **Show details** to change a program, choose optional files or inspect the source, signing key, startup commands and changes. Sharing with your assistant is off by default. If you turn it on, messaging your assistant in a chat the extension created also sends recent extension updates and your replies.

A package with a chat helper is bound to the chat you install it from. Installing from a new chat saves it without sending a message to an AI provider. A paired one needs that chat to be in a project. Updates keep that binding, the source and the panel and helper ids. Only one chat helper can run, manual or installed. Manual `panels/*.json` and `chat-extension.json` files are shown as **Manual**, are never changed, and keep their ids.

After disabling or uninstalling a managed helper, its saved events, questions and answers remain visible as read-only history. They do not enter model context or go to a different helper. If the inbox moves outside its saved project folder, Smaller Talk skips the package and reports the problem in `/extension list`.

Uninstalling remembers the id, source, chat and signing key, so a different source cannot take that id. To forget them, delete `extensions/records/<id>.json` in the data folder while the app is closed.

## Package format

`extension.json` at the top of the folder:

```json
{
  "schema": 1,
  "id": "notes",
  "name": "Notes",
  "version": "1.0",
  "protocols": {"panel": 1, "chat": 1},
  "files": ["panel.py", "bridge.py"],
  "settings": [{"name": "python", "label": "Python", "kind": "executable", "suggest": ["/usr/bin/python3"]}],
  "panel": {"id": "notes", "name": "Notes", "command": "{setting:python}", "args": ["{package}/panel.py"]},
  "chat": {"id": "notes-chat", "paired": true, "command": "{setting:python}", "args": ["{package}/bridge.py", "--chat", "{chat}"]}
}
```

- `panel`, `chat` or both, each with its protocol listed. `paired` needs a panel.
- `files`: everything the programs need. Only these and `extension.json` are copied. No links.
- An optional `description` explains the extension in one line of up to 180 characters.
- `settings` accepts up to eight paths of kind `file` or `executable`. The first valid path in `suggest` is preselected. Use `~/` for paths under the user’s home folder. With `"optional": true`, an omitted setting expands to an empty string. A previously selected file that disappears requires a new choice.
- `command` and `args` can use `{package}` (the installed copy), `{setting:name}` and `{data}` (a stable folder under `extensions/data/<id>` in this profile). The extension creates its data folder when needed. Updates and removal preserve it. With a chat helper, `{chat}`, `{chat_title}` and `{project}` are also available. A command must resolve to an absolute path.

## GitHub releases

The latest release must carry `smaller-talk-extension.tar.gz` (`extension.json` at the top level, regular files only), its `smaller-talk-extension.tar.gz.minisig` and `smaller-talk-extension.pub`, made with [minisign](https://jedisct1.github.io/minisign/). Use an Ed25519 key. With Minisign 2, select Ed25519 explicitly using `minisign -G -E` when generating the key. The default `.minisig2` format is unsupported. Keep the private key outside the release folder.

```sh
minisign -S -s /path/to/minisign.key -m smaller-talk-extension.tar.gz -x smaller-talk-extension.tar.gz.minisig
```

On first install, compare the signing key under **Show details** with the one the author publishes. Installing pins that key to the repository. Later releases must be signed with it. Archives are limited to 20 MiB (40 MiB unpacked, 10 MiB per file). Nothing is built and no install script runs.

## Checks

```sh
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-infrastructure --lib packages
SQLX_OFFLINE=true cargo test --locked -p smaller-talk-desktop --bin smaller-talk-desktop manage_extensions
```

### Give the assistant a reference

A managed package with a paired chat helper can list a UTF-8 file named `assistant-reference.md` in its manifest. Keep it to 2,048 bytes or less. Include a short description, relevant documentation links and paths relative to the installation folder. Leave out secrets. **Show details** displays the reference before installation.

When you send a message in the installation project, the assistant receives this static reference, the package name, version and installation folder as quoted documentation. It grants no permissions. This works with workflow history sharing off. Other projects, unassigned chats and manual helpers receive no reference. Restart after updating, disabling or removing the extension. Earlier messages in a provider session may still contain old information.
