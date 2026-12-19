SELECT COUNT(*) FROM extension_requests
WHERE extension_id = ? AND chat_id = ? AND kind = 'question' AND answer IS NULL;
