-- Earlier turns only recorded the start of the assistant segment.
ALTER TABLE turns ADD COLUMN completed_at_ms INTEGER;
