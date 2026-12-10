INSERT INTO schedules (id, title, prompt, project_id, provider, model, effort, permission_mode,
    cadence, enabled, next_due_at, keep_runs, deadline_minutes, created_at)
VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT(id) DO UPDATE SET
    title = excluded.title, prompt = excluded.prompt, project_id = excluded.project_id,
    provider = excluded.provider, model = excluded.model, effort = excluded.effort,
    permission_mode = excluded.permission_mode, cadence = excluded.cadence,
    enabled = excluded.enabled, next_due_at = excluded.next_due_at,
    keep_runs = excluded.keep_runs, deadline_minutes = excluded.deadline_minutes;
