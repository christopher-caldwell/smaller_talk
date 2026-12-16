SELECT f.text FROM final_answers f JOIN messages m ON m.id = f.message_id
WHERE m.chat_id = ? AND f.message_id = ?
