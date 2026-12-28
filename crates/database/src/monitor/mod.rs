use crate::SqliteChatStore;
use async_trait::async_trait;
use smaller_talk_application::{
    ChangeFeed, HistoryCursor, ListedChat, MessagePreview, MonitorQueries, PersistenceError,
};
use smaller_talk_domain::MessageRole;
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::path::PathBuf;
use tokio::sync::Mutex;
use uuid::Uuid;

fn parse(id: &str) -> Result<Uuid, PersistenceError> {
    Uuid::parse_str(id).map_err(PersistenceError::new)
}

impl SqliteChatStore {
    async fn listed(
        &self,
        chat: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<ListedChat>, PersistenceError> {
        let chat = chat.map(|id| id.to_string());
        let limit = limit as i64;
        sqlx::query_file!("src/monitor/sql/listed_chats.sql", chat, chat, limit)
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(|row| {
                Ok(ListedChat {
                    id: parse(&row.id)?,
                    title: row.title,
                    project: row.project_id.as_deref().map(parse).transpose()?,
                    parent: row.parent_id.as_deref().map(parse).transpose()?,
                    updated_at_ms: row.updated_at,
                    queued: row.queued.max(0) as u64,
                    paused: row.paused != 0,
                    last_reply: row.last_reply.as_deref().map(parse).transpose()?,
                })
            })
            .collect()
    }
}

#[async_trait]
impl MonitorQueries for SqliteChatStore {
    async fn listed_chats(&self, limit: usize) -> Result<Vec<ListedChat>, PersistenceError> {
        self.listed(None, limit).await
    }

    async fn listed_chat(&self, chat: Uuid) -> Result<Option<ListedChat>, PersistenceError> {
        Ok(self.listed(Some(chat), 1).await?.pop())
    }

    async fn message_previews(
        &self,
        chat: Uuid,
        before: Option<HistoryCursor>,
        limit: usize,
        preview_chars: usize,
    ) -> Result<Vec<MessagePreview>, PersistenceError> {
        let chat = chat.to_string();
        let (time, id) = before.map_or((i64::MAX, String::new()), |c| {
            (c.created_at_ms, c.id.to_string())
        });
        let (chars, limit) = (preview_chars as i64, limit as i64);
        sqlx::query_file!(
            "src/monitor/sql/message_previews.sql",
            chars,
            chars,
            chat,
            time,
            id,
            limit
        )
        .fetch_all(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .into_iter()
        .map(|row| {
            Ok(MessagePreview {
                id: parse(&row.id)?,
                role: if row.role == "user" {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                text: row.text,
                truncated: row.truncated != 0,
                created_at_ms: row.created_at,
            })
        })
        .collect()
    }

    async fn message_chunk(
        &self,
        chat: Uuid,
        message: Uuid,
        offset: usize,
        chars: usize,
    ) -> Result<Option<(String, bool)>, PersistenceError> {
        let (chat, message) = (chat.to_string(), message.to_string());
        let (offset, chars) = (offset.min(i32::MAX as usize) as i64, chars as i64);
        Ok(sqlx::query_file!(
            "src/monitor/sql/message_chunk.sql",
            offset,
            chars,
            offset,
            chars,
            chat,
            message
        )
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .map(|row| (row.text, row.more != 0)))
    }
}

/// SQLite's `data_version` on a connection that never writes: it moves after every commit
/// made by any other connection. The connection opens on first use, so it costs nothing while
/// no phone is reading.
pub struct SqliteChangeFeed {
    path: PathBuf,
    connection: Mutex<Option<SqliteConnection>>,
}

impl SqliteChangeFeed {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            connection: Default::default(),
        }
    }
}

#[async_trait]
impl ChangeFeed for SqliteChangeFeed {
    async fn version(&self) -> Result<i64, PersistenceError> {
        let mut held = self.connection.lock().await;
        let connection = match &mut *held {
            Some(connection) => connection,
            empty => {
                let options = SqliteConnectOptions::new()
                    .filename(&self.path)
                    .read_only(true);
                empty.insert(
                    SqliteConnection::connect_with(&options)
                        .await
                        .map_err(PersistenceError::new)?,
                )
            }
        };
        sqlx::query_scalar("PRAGMA data_version")
            .fetch_one(connection)
            .await
            .map_err(PersistenceError::new)
    }
}
