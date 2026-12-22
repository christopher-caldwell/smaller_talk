SELECT target_id, created_chat FROM extension_threads
WHERE extension_id = ? AND chat_id = ? AND thread_id = ?;
