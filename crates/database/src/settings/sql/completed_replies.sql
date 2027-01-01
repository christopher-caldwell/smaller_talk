SELECT message_id AS "message_id!: String", MAX(completed_at_ms) AS "completed_at_ms?: i64"
FROM (
    SELECT completed_message_id AS message_id, completed_at_ms FROM turns
    WHERE chat_id = ? AND completed_message_id IS NOT NULL
    UNION ALL
    SELECT f.message_id, NULL FROM final_answers f JOIN messages m ON m.id = f.message_id WHERE m.chat_id = ?
) GROUP BY message_id
