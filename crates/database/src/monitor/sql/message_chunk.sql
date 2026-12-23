SELECT substr(body, ? + 1, ?) AS "text!: String", length(body) > ? + ? AS "more!: i64"
FROM messages
WHERE chat_id = ? AND id = ?;
