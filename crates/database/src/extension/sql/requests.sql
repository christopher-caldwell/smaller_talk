-- A thread is scoped to the original binding. Never fall back to that binding when
-- a routed conversation has been deleted or moved to a different project.
SELECT r.extension_id, r.request_id, r.thread_id,
       coalesce(t.target_id, r.chat_id) AS "chat_id!: String", r.kind, r.author, r.body,
       r.received_at, r.answer, r.answered_at, r.resolved_at
FROM extension_requests AS r
LEFT JOIN extension_threads AS t USING (extension_id, chat_id, thread_id)
WHERE r.extension_id = ?1 AND r.chat_id = ?2
  AND (?4 IS NULL OR (t.target_id = ?4 AND EXISTS (
    SELECT 1 FROM extension_threads owner
    WHERE owner.extension_id = r.extension_id AND owner.chat_id = r.chat_id
      AND owner.target_id = t.target_id AND owner.created_chat = 1
  )))
  AND (r.thread_id IS NULL OR EXISTS (
    SELECT 1 FROM chat_settings a JOIN chat_settings b ON a.project_id = b.project_id
    WHERE a.chat_id = r.chat_id AND b.chat_id = t.target_id
  ))
  AND ((r.kind = 'question' AND r.resolved_at IS NULL)
       OR r.rowid IN (
           SELECT rowid FROM extension_requests
           WHERE extension_id = ?1 AND chat_id = ?2
           ORDER BY received_at DESC, rowid DESC LIMIT ?3
       ))
ORDER BY r.received_at, r.rowid;
