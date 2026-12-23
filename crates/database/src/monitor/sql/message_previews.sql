SELECT id AS "id!: String", role AS "role!: String", substr(body, 1, ?) AS "text!: String",
  length(body) > ? AS "truncated!: i64", created_at AS "created_at!: i64"
FROM messages
WHERE chat_id = ? AND (created_at, id) < (?, ?)
ORDER BY created_at DESC, id DESC
LIMIT ?;
