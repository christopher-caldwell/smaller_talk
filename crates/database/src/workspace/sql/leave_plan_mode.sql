UPDATE chat_settings SET payload = json_set(payload, '$.execution.plan_mode', json('false')) WHERE chat_id = ?;
