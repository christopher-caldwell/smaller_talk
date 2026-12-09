UPDATE message_queue SET payload = ? WHERE id = ? AND chat_id = ? AND state = 'pending';
