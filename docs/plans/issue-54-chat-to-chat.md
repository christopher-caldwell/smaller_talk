# Ask an existing chat a question

[Issue #54](https://github.com/christopher-caldwell/smaller_talk/issues/54)

In Chat B, the user writes “Ask Chat A why it chose SQLite.” B prepares the question. The user checks the destination and wording, then sends it. A answers in its own context. B receives the answer and explains it to the user. Neither chat moves in the sidebar.

## Proposed scope

Treat each question as permission for one exchange. This keeps the feature useful between unrelated chats without giving agents a directory of chats or access to past answers. The preview matters because A may use a different provider, working folder or permission mode. Keep the existing parent and child tools unchanged.

## Implementation

1. **Resolve and confirm the recipient.** Add an asynchronous `ask_chat(title, question)` tool to the existing Claude and Codex MCP server in `crates/infrastructure/src/linked_chats/tools.rs`. In `LinkedChatService`, use the authenticated caller and match an exact active chat title, ignoring case and surrounding whitespace. Refuse blank questions, self-targets and scheduled runs. If the title is missing or ambiguous, ask the user for a unique title without guessing or listing other chats. Reuse the schedule tools’ `AppApprovals` pattern to show both chats, A’s project and provider, the question and the automatic return of A’s answer. Recheck the chosen ID and eligibility after approval. Update Linked Chats settings copy to explain the new tool and keep it behind that switch.

2. **Queue the question.** Reuse `LinkedChatService::deliver` in `crates/application/src/links.rs`. Label the question as agent-authored with B’s title and ID. Persist a distinct question origin alongside the queue message ID and sender in `message_origins`. Extend its SQLite kind constraint in a new migration, preserve existing rows and refresh affected SQLx metadata. Leave `chat_links` alone. Return “queued” immediately so B can end its turn. A’s existing queue handles busy, paused and unopened chats.

3. **Return only the answer to that question.** In `crates/application/src/links/watch.rs`, check the finished turn’s input IDs for a question before the parent-only logic. On success, queue the original answer from that turn back to B as an attributed note, bounded by the existing answer size limit. Mark truncation and direct the user to A for the rest. A note cannot trigger another automatic reply. Keep questions out of Steer and suppress automatic sharing if other inputs joined the turn. For mixed inputs, failure or a missing answer, send only a short status. Respect Stop, disabled tools and archived or deleted recipients. Surface delivery errors without silently retrying.

## Verification

Extend `crates/desktop/tests/linked_chats.rs` with two independently created chats. Verify approval, queueing behind unrelated work, and one attributed reply to B containing only A’s answer to the question. Check that neither chat gains a parent or permission to call `read_linked_chat` on the other.

Cover ambiguous titles, denied approval, disabled tools, a removed recipient and mixed inputs. Resume a queued question after restart to verify that the sender survives. Run the linked-chat integration tests and smoke-test the example with A’s tab closed. Confirm the preview, unchanged sidebar and final explanation in B.
