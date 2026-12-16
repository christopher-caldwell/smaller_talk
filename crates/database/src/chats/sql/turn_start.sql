SELECT MAX(created_at) AS "latest?: i64",
       EXISTS(SELECT 1 FROM messages WHERE chat_id = ?1 AND id = ?2) AS "retry!: bool"
FROM messages WHERE chat_id = ?1
