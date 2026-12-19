UPDATE extension_requests SET answer = ?, answered_at = ?
WHERE extension_id = ? AND chat_id = ? AND request_id = ? AND kind = 'question' AND answer IS NULL;
