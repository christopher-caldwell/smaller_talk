SELECT id, schedule_id, chat_id, due_at, started_at, finished_at, outcome, detail
FROM schedule_runs WHERE schedule_id = ?
ORDER BY COALESCE(started_at, due_at) DESC, rowid DESC LIMIT ?;
