-- A saved prompt the app runs as a new chat at the times its cadence names.
CREATE TABLE schedules (
    id TEXT PRIMARY KEY NOT NULL,
    title TEXT NOT NULL,
    prompt TEXT NOT NULL,
    -- The project whose folder the run uses; NULL is the folder the app was launched in.
    project_id TEXT,
    provider TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    permission_mode TEXT NOT NULL,
    -- A preset as JSON, such as {"kind":"daily","hour":9,"minute":0}. Local time.
    cadence TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    -- UTC milliseconds. NULL while the schedule is off.
    next_due_at INTEGER,
    keep_runs INTEGER NOT NULL DEFAULT 10 CHECK (keep_runs > 0),
    deadline_minutes INTEGER NOT NULL DEFAULT 30 CHECK (deadline_minutes > 0),
    created_at INTEGER NOT NULL
);

-- One firing of a schedule. A run with no outcome is still going.
CREATE TABLE schedule_runs (
    id TEXT PRIMARY KEY NOT NULL,
    schedule_id TEXT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    chat_id TEXT REFERENCES chats(id) ON DELETE SET NULL,
    due_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    outcome TEXT CHECK (outcome IN (
        'completed', 'failed', 'stopped', 'timed_out', 'missed', 'interrupted', 'skipped'
    )),
    -- Why a run failed, for the settings tab.
    detail TEXT
);
CREATE INDEX schedule_runs_schedule ON schedule_runs(schedule_id, due_at);
CREATE INDEX schedule_runs_chat ON schedule_runs(chat_id);
