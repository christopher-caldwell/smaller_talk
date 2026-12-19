-- Plain-text requests from a user-configured local extension, kept per extension, chat and request id.
-- A question is open until answered, answered until the extension acknowledges, then resolved.
CREATE TABLE extension_requests (
    extension_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('event', 'question')),
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    received_at INTEGER NOT NULL,
    answer TEXT,
    answered_at INTEGER,
    resolved_at INTEGER,
    PRIMARY KEY (extension_id, chat_id, request_id)
);
CREATE INDEX extension_requests_by_chat ON extension_requests (extension_id, chat_id, received_at);
