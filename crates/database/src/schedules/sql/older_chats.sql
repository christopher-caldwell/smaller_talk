SELECT chat_id AS "chat_id!" FROM schedule_runs
WHERE schedule_id = ? AND chat_id IS NOT NULL
ORDER BY COALESCE(started_at, due_at) DESC, rowid DESC
LIMIT -1 OFFSET ?
