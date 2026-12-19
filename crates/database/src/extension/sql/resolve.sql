UPDATE extension_requests SET resolved_at = ?
WHERE extension_id = ? AND chat_id = ? AND request_id = ? AND answer IS NOT NULL AND resolved_at IS NULL;
