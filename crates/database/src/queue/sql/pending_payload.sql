SELECT payload FROM message_queue WHERE id = ? AND chat_id = ? AND state = 'pending';
