-- Keep the newest requests of this extension and chat. A question still waiting for its answer or
-- acknowledgment stays.
DELETE FROM extension_requests
WHERE extension_id = ?1 AND chat_id = ?2
  AND (kind = 'event' OR resolved_at IS NOT NULL)
  AND rowid NOT IN (
      SELECT rowid FROM extension_requests
      WHERE extension_id = ?1 AND chat_id = ?2
      ORDER BY received_at DESC, rowid DESC
      LIMIT ?3
  );
