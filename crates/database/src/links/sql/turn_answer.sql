-- Steering inputs belong to this turn. The first unrelated user message starts the next.
WITH inputs AS (SELECT value FROM json_each(?1)),
first_input AS (
    SELECT created_at, id FROM messages WHERE chat_id = ?2 AND id IN inputs
    ORDER BY created_at, id LIMIT 1
),
next_turn AS (
    SELECT created_at, id FROM messages
    WHERE chat_id = ?2 AND role = 'user' AND id NOT IN inputs
      AND (created_at, id) > (SELECT * FROM first_input)
    ORDER BY created_at, id LIMIT 1
)
SELECT COALESCE(f.text, m.body) AS "answer!: String"
FROM messages m LEFT JOIN final_answers f ON f.message_id = m.id
WHERE m.chat_id = ?2 AND m.role = 'assistant'
  AND (m.created_at, m.id) > (SELECT * FROM first_input)
  AND (NOT EXISTS (SELECT 1 FROM next_turn) OR (m.created_at, m.id) < (SELECT * FROM next_turn))
ORDER BY m.created_at DESC, m.id DESC LIMIT 1
