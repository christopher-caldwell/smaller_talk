INSERT INTO chat_delegations (chat_id, delegations)
SELECT id, ? FROM chats WHERE id = ?
ON CONFLICT(chat_id) DO UPDATE SET delegations = excluded.delegations;
