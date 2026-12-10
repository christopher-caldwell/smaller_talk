UPDATE schedule_runs SET outcome = ?, finished_at = ?, detail = ?
WHERE id = ? AND outcome IS NULL;
