-- The newest requests of this extension and chat, plus every question not yet resolved, so a
-- pending question stays reachable however many newer events arrived.
SELECT extension_id, request_id, chat_id, kind, author, body, received_at, answer, answered_at, resolved_at
FROM (
    SELECT rowid AS position, extension_id, request_id, chat_id, kind, author, body, received_at,
           answer, answered_at, resolved_at
    FROM extension_requests
    WHERE extension_id = ?1 AND chat_id = ?2
      AND ((kind = 'question' AND resolved_at IS NULL)
           OR rowid IN (
               SELECT rowid FROM extension_requests
               WHERE extension_id = ?1 AND chat_id = ?2
               ORDER BY received_at DESC, rowid DESC LIMIT ?3
           ))
)
ORDER BY received_at, position;
