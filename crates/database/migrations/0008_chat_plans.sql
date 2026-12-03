-- Each chat's current step-by-step list, as JSON owned by the domain's ChatPlan.
CREATE TABLE chat_plans (
    chat_id TEXT PRIMARY KEY NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    plan TEXT NOT NULL
);
