SELECT c.id AS "id!: String",
  CASE WHEN trim(c.title) IN ('', 'Untitled') THEN
    COALESCE((SELECT substr(m.body, 1, 200) FROM messages m WHERE m.chat_id = c.id AND m.role = 'user' ORDER BY m.created_at, m.id LIMIT 1), c.title)
  ELSE c.title END AS "title!: String",
  s.project_id AS "project_id: String",
  (SELECT COUNT(*) FROM message_queue q WHERE q.chat_id = c.id AND q.state <> 'dispatching') AS "queued!: i64",
  EXISTS(SELECT 1 FROM queue_state p WHERE p.chat_id = c.id AND p.reason IS NOT NULL) AS "paused!: i64",
  (SELECT m.id FROM messages m WHERE m.chat_id = c.id AND m.role = 'assistant' ORDER BY m.created_at DESC, m.id DESC LIMIT 1) AS "last_reply?: String",
  COALESCE((SELECT m.created_at FROM messages m WHERE m.chat_id = c.id ORDER BY m.created_at DESC, m.id DESC LIMIT 1), c.created_at) AS "updated_at!: i64",
  l.parent_chat_id AS "parent_id?: String"
FROM chats c LEFT JOIN chat_settings s ON s.chat_id = c.id
LEFT JOIN chat_links l ON l.child_chat_id = c.id
WHERE c.archived_at IS NULL AND (? IS NULL OR c.id = ?)
ORDER BY "updated_at!: i64" DESC, c.created_at DESC, c.id DESC
LIMIT ?;
