UPDATE chat_links SET automatic_wakeups = automatic_wakeups + 1
WHERE child_chat_id = ? AND automatic_wakeups < ?
RETURNING automatic_wakeups;
