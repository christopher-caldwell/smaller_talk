SELECT EXISTS(SELECT 1 FROM schedule_runs WHERE chat_id = ?) AS "scheduled!: bool";
