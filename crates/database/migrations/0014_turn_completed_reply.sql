-- The assistant message that ended a successful turn. Older rows stay NULL; their replies are
-- recognized only through final_answers, and the rest are not guessed.
ALTER TABLE turns ADD COLUMN completed_message_id TEXT;
