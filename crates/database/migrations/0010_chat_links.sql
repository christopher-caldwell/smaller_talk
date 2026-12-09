-- A chat started by another chat's agent. One level only: a child never starts chats.
-- Deleting either chat removes the link; a deleted parent's children become ordinary chats.
CREATE TABLE chat_links (
    child_chat_id TEXT PRIMARY KEY NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    parent_chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    -- Notes and messages this child has woken its parent with since the user last wrote there.
    automatic_wakeups INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX chat_links_parent ON chat_links(parent_chat_id);

-- Which agent wrote a user-role message. Written at enqueue, where the queue entry's id is
-- already the id the message will have, so there is no reference to messages(id).
CREATE TABLE message_origins (
    message_id TEXT PRIMARY KEY NOT NULL,
    chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    -- Not a reference: the note keeps its origin after that chat is deleted.
    origin_chat_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('brief', 'message', 'note'))
);
