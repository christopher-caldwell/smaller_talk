SELECT m.id AS "id!", m.role AS "role!", m.created_at AS "created_at!",
    COALESCE(f.text, m.body) AS "text!: String",
    f.message_id IS NOT NULL AS "final_answer!: bool",
    (SELECT t.status FROM turns t
     WHERE m.role = 'user' AND t.chat_id = m.chat_id
       AND (t.user_message_id = m.id
         OR EXISTS (SELECT 1 FROM turn_inputs i WHERE i.turn_id = t.id AND i.message_id = m.id))
     ORDER BY t.rowid DESC LIMIT 1) AS "turn_status?: String"
FROM messages m LEFT JOIN final_answers f ON f.message_id = m.id
WHERE m.chat_id = ?1 AND (m.created_at, m.id) >= (?2, ?3)
ORDER BY m.created_at, m.id
LIMIT ?4
