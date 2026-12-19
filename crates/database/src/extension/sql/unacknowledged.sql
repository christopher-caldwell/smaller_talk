SELECT request_id AS "request_id!", answer AS "answer!"
FROM extension_requests
WHERE extension_id = ? AND chat_id = ? AND answer IS NOT NULL AND resolved_at IS NULL
ORDER BY answered_at, rowid;
