UPDATE chat_links SET automatic_wakeups = 0 WHERE parent_chat_id = ? AND automatic_wakeups > 0;
