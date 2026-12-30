-- One statement, so an entry can never be read without the origin saved before it.
SELECT q.id, q.chat_id, q.payload, q.state, q.error, o.kind AS "origin_kind?"
FROM message_queue q
LEFT JOIN message_origins o ON o.message_id = q.id AND o.chat_id = q.chat_id
WHERE q.chat_id = ?
ORDER BY q.ordinal;
