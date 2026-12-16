use smaller_talk_database::{
    SqliteChatStore, create_empty_database, migrate_existing, open_existing,
};
use std::{path::Path, sync::Arc};

pub async fn store(path: &Path) -> Arc<SqliteChatStore> {
    create_empty_database(path).await.unwrap();
    migrate_existing(path).await.unwrap();
    Arc::new(SqliteChatStore::new(open_existing(path).await.unwrap()))
}
