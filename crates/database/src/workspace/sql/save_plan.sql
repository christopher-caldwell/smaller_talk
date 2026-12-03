INSERT INTO chat_plans (chat_id, plan)
SELECT id, ? FROM chats WHERE id = ?
ON CONFLICT(chat_id) DO UPDATE SET plan = excluded.plan;
