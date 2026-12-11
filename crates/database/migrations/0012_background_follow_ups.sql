-- A chat also marks the reply an agent started by itself when background work it started
-- ended ('background'). SQLite cannot change a CHECK constraint in place, so the table is
-- rebuilt with its rows.
CREATE TABLE message_origins_next (
    message_id TEXT PRIMARY KEY NOT NULL,
    chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    -- Not a reference: the note keeps its origin after that chat is deleted.
    origin_chat_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('brief', 'message', 'note', 'background'))
);
INSERT INTO message_origins_next (message_id, chat_id, origin_chat_id, kind)
SELECT message_id, chat_id, origin_chat_id, kind FROM message_origins;
DROP TABLE message_origins;
ALTER TABLE message_origins_next RENAME TO message_origins;
