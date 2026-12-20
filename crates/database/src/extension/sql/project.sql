SELECT project_id AS "project_id!" FROM chat_settings JOIN chats ON id = chat_id
WHERE chat_id = ? AND project_id IS NOT NULL AND archived_at IS NULL;
