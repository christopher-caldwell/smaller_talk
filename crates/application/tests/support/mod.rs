//! Shared wiring for the SQLite-backed queue tests.
use smaller_talk_application::*;
use smaller_talk_database::{SqliteChatStore, SqliteUnitOfWork};
use smaller_talk_infrastructure::testing::{Agent, Run};
use std::{path::Path, sync::Arc};
use tokio::sync::mpsc;

pub fn conversation(
    db: &Arc<SqliteChatStore>,
    folder: &Path,
) -> (ConversationService, mpsc::UnboundedReceiver<Run>) {
    let (tx, runs) = mpsc::unbounded_channel();
    let service = ConversationService::new(
        db.clone(),
        db.clone(),
        db.clone(),
        db.clone(),
        Arc::new(Agent(tx)),
        folder.into(),
    )
    .with_workspace(db.clone(), db.clone())
    .with_accepted_input_writes(db.clone())
    .with_settings(db.clone())
    .with_display(db.clone());
    (service, runs)
}

pub fn queue(
    db: &Arc<SqliteChatStore>,
    conversation: Arc<ConversationService>,
) -> (QueueCoordinator, mpsc::UnboundedReceiver<QueueEvent>) {
    let (output, events) = mpsc::unbounded_channel();
    let queue = QueueCoordinator::start(
        db.clone(),
        db.clone(),
        Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
            db.clone(),
            db.clone(),
        )),
        conversation,
        output,
    );
    (queue, events)
}
