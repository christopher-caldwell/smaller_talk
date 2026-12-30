# Linked chats and reading other chats

Turn on **Linked chats** in Settings to give agents these tools. It is off by default.

| Tool | What the agent gets |
| --- | --- |
| `start_chat` | A new linked chat for a separate piece of work. |
| `send_message` | Sends a message to a linked chat. |
| `ask_chat` | Sends a question to any chat after you approve it. |
| `list_linked_chats` | The linked chats and their state. |
| `read_linked_chat` | Another chat's latest answer, cut at 16 KiB. |
| `read_chat_history` | All of another chat's saved messages, a page at a time. |

Name the other chat by its UUID or unique exact title, for example "read the whole history of the chat called Release notes". A chat cannot read itself with these tools.

## Approval

A chat can read the chat that started it and the chats it started without asking. For any other chat, Smaller Talk shows a card for **every read**: each latest answer, and each page of history. A history card says that the page includes what you wrote as well as what the agent answered. Declining shares nothing. Approving does not link the chats. A long chat takes several pages, so it asks several times.

## History pages

`read_chat_history` takes `chat_id` and an optional `cursor`. It returns JSON with `messages`, oldest first, and `next_cursor`, which is `null` on the last page. A page holds at most 50 messages and 16 KiB of message text as encoded in JSON.

Each entry has `message_id`, `role`, `created_at`, `text`, `offset` and `complete`. A message too long for one page has `complete: false` and continues at the start of the next page under the same `message_id`. `offset` is the byte where that part starts, so joining the parts restores the message.

- An assistant entry's text is the stored final answer where there is one (`final_answer: true`). Otherwise it is the transcript text, which can include commentary or be a partial reply from a failed or stopped turn.
- A user entry can have `turn_status`: `completed`, `failed`, `interrupted` or `running`, for the latest turn that took the message.
- Messages still waiting in the queue, and the reply of a turn that is still running, are not in history yet. Attachments and activity records are not included.

Pass a cursor back unchanged, with the same chat. The tool rejects a cursor from another chat, a missing message, a change in text length or a switch between transcript and final answer. It cannot detect same-length edits to the same source. If a cursor fails, start again without one.
