SELECT r.chat_id AS "chat_id!", r.schedule_id, s.title
FROM schedule_runs r JOIN schedules s ON s.id = r.schedule_id
WHERE r.chat_id IS NOT NULL;
