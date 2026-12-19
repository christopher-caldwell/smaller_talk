SELECT extension_id, request_id, chat_id, kind, author, body, received_at, answer, resolved_at
FROM extension_requests WHERE extension_id = ? AND chat_id = ? AND request_id = ?;
