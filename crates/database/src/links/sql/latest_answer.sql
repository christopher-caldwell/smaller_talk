SELECT COALESCE(f.text, m.body) AS "answer!: String"
FROM messages m LEFT JOIN final_answers f ON f.message_id = m.id
WHERE m.chat_id = ? AND m.role = 'assistant'
ORDER BY m.created_at DESC, m.id DESC LIMIT 1
