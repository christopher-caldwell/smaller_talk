INSERT INTO extension_requests (extension_id, request_id, chat_id, kind, author, body, received_at, thread_id)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT (extension_id, chat_id, request_id) DO NOTHING;
