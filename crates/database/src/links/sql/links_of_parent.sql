SELECT child_chat_id, parent_chat_id, created_at, automatic_wakeups FROM chat_links WHERE parent_chat_id = ? ORDER BY created_at, child_chat_id;
