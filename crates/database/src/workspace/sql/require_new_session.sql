INSERT INTO chat_settings (chat_id, project_id, payload) SELECT id, NULL, ?2 FROM chats WHERE id = ?1
ON CONFLICT(chat_id) DO UPDATE SET payload = json_set(chat_settings.payload, '$.new_session', json('true'));
