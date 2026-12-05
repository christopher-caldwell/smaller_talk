-- Each chat's delegated runs, as JSON owned by the domain's ChatDelegations.
CREATE TABLE chat_delegations (
    chat_id TEXT PRIMARY KEY NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    delegations TEXT NOT NULL
);
