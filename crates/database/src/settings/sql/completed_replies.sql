SELECT completed_message_id AS "message_id!: String" FROM turns WHERE chat_id = ? AND completed_message_id IS NOT NULL
UNION
SELECT f.message_id FROM final_answers f JOIN messages m ON m.id = f.message_id WHERE m.chat_id = ?
