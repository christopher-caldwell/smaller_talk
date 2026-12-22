-- Keep the transport binding and request identity stable. Deleted destinations leave a
-- tombstone so a late event never recreates a deleted conversation or goes to the inbox.
CREATE TABLE extension_threads (
    extension_id TEXT NOT NULL,
    chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL,
    target_id TEXT REFERENCES chats(id) ON DELETE SET NULL,
    created_chat INTEGER NOT NULL,
    PRIMARY KEY (extension_id, chat_id, thread_id)
);
ALTER TABLE extension_requests ADD COLUMN thread_id TEXT;
