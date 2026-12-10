SELECT id, title, prompt, project_id, provider, model, effort, permission_mode, cadence,
    enabled, next_due_at, keep_runs, deadline_minutes, created_at
FROM schedules ORDER BY created_at, id;
