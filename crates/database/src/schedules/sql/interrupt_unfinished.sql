UPDATE schedule_runs SET outcome = 'interrupted', finished_at = ?,
    detail = 'The app quit while this run was going.'
WHERE outcome IS NULL;
