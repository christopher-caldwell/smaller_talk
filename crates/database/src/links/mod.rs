use crate::SqliteChatStore;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use smaller_talk_application::{LinkStore, NewChat, PersistenceError};
use smaller_talk_domain::*;
use uuid::Uuid;

struct LinkRow {
    child_chat_id: String,
    parent_chat_id: String,
    created_at: i64,
    automatic_wakeups: i64,
}

impl TryFrom<LinkRow> for ChatLink {
    type Error = PersistenceError;
    fn try_from(row: LinkRow) -> Result<Self, Self::Error> {
        Ok(ChatLink {
            child: Uuid::parse_str(&row.child_chat_id).map_err(PersistenceError::new)?,
            parent: Uuid::parse_str(&row.parent_chat_id).map_err(PersistenceError::new)?,
            created_at: DateTime::<Utc>::from_timestamp_millis(row.created_at).ok_or_else(
                || PersistenceError::new(std::io::Error::other("invalid link timestamp")),
            )?,
            automatic_wakeups: u32::try_from(row.automatic_wakeups)
                .map_err(PersistenceError::new)?,
        })
    }
}

struct HistoryRow {
    id: String,
    role: String,
    created_at: i64,
    text: String,
    final_answer: bool,
    turn_status: Option<String>,
}

impl TryFrom<HistoryRow> for HistoryMessage {
    type Error = PersistenceError;
    fn try_from(row: HistoryRow) -> Result<Self, Self::Error> {
        let invalid =
            |what: &str| PersistenceError::new(std::io::Error::other(format!("invalid {what}")));
        Ok(HistoryMessage {
            id: Uuid::parse_str(&row.id).map_err(PersistenceError::new)?,
            role: match row.role.as_str() {
                "user" => MessageRole::User,
                "assistant" => MessageRole::Assistant,
                _ => return Err(invalid("message role")),
            },
            created_at: DateTime::<Utc>::from_timestamp_millis(row.created_at)
                .ok_or_else(|| invalid("message timestamp"))?,
            text: row.text,
            final_answer: row.final_answer,
            turn_status: row.turn_status,
        })
    }
}

struct OriginRow {
    message_id: String,
    chat_id: String,
    origin_chat_id: String,
    kind: String,
}

#[async_trait]
impl LinkStore for SqliteChatStore {
    async fn latest_answer(&self, chat: Uuid) -> Result<Option<String>, PersistenceError> {
        let chat = chat.to_string();
        sqlx::query_file_scalar!("src/links/sql/latest_answer.sql", chat)
            .fetch_optional(self.pool())
            .await
            .map_err(PersistenceError::new)
    }
    async fn history_from(
        &self,
        chat: Uuid,
        from: Option<(DateTime<Utc>, Uuid)>,
        limit: usize,
    ) -> Result<Vec<HistoryMessage>, PersistenceError> {
        let chat = chat.to_string();
        let (created_at, id) = from.map_or((i64::MIN, String::new()), |(at, id)| {
            (at.timestamp_millis(), id.to_string())
        });
        let limit = i64::try_from(limit).map_err(PersistenceError::new)?;
        sqlx::query_file_as!(
            HistoryRow,
            "src/links/sql/history_from.sql",
            chat,
            created_at,
            id,
            limit
        )
        .fetch_all(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .into_iter()
        .map(HistoryMessage::try_from)
        .collect()
    }
    async fn turn_answer(
        &self,
        chat: Uuid,
        inputs: &[Uuid],
    ) -> Result<Option<String>, PersistenceError> {
        let inputs = serde_json::to_string(inputs).map_err(PersistenceError::new)?;
        let chat = chat.to_string();
        sqlx::query_file_scalar!("src/links/sql/turn_answer.sql", inputs, chat)
            .fetch_optional(self.pool())
            .await
            .map_err(PersistenceError::new)
    }
    async fn start_linked_chat(
        &self,
        chat: NewChat,
        preferences: ChatPreferences,
        brief: QueuedMessage,
        parent: Uuid,
    ) -> Result<(), PersistenceError> {
        let mut tx = self.pool().begin().await.map_err(PersistenceError::new)?;
        let id = chat.id.to_string();
        let created_at = chat.created_at.timestamp_millis();
        Self::insert_queued_chat(&mut tx, &chat, &preferences, &brief).await?;
        let entry = brief.id.to_string();
        let parent = parent.to_string();
        sqlx::query_file!("src/links/sql/insert_link.sql", id, parent, created_at)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        let kind = OriginKind::Brief.key();
        sqlx::query_file!("src/links/sql/record_origin.sql", entry, id, parent, kind)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)
    }

    async fn link_of_child(&self, child: Uuid) -> Result<Option<ChatLink>, PersistenceError> {
        let child = child.to_string();
        sqlx::query_file_as!(LinkRow, "src/links/sql/link_of_child.sql", child)
            .fetch_optional(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .map(ChatLink::try_from)
            .transpose()
    }

    async fn links_of_parent(&self, parent: Uuid) -> Result<Vec<ChatLink>, PersistenceError> {
        let parent = parent.to_string();
        sqlx::query_file_as!(LinkRow, "src/links/sql/links_of_parent.sql", parent)
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(ChatLink::try_from)
            .collect()
    }

    async fn count_wakeup(&self, child: Uuid, cap: u32) -> Result<Option<u32>, PersistenceError> {
        let child = child.to_string();
        let cap = i64::from(cap);
        sqlx::query_file_scalar!("src/links/sql/count_wakeup.sql", child, cap)
            .fetch_optional(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .map(|count| u32::try_from(count).map_err(PersistenceError::new))
            .transpose()
    }

    async fn return_wakeup(&self, child: Uuid) -> Result<(), PersistenceError> {
        let child = child.to_string();
        sqlx::query_file!("src/links/sql/return_wakeup.sql", child)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn reset_wakeups(&self, parent: Uuid) -> Result<(), PersistenceError> {
        let parent = parent.to_string();
        sqlx::query_file!("src/links/sql/reset_wakeups.sql", parent)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn record_origin(&self, origin: &MessageOrigin) -> Result<(), PersistenceError> {
        let message = origin.message_id.to_string();
        let chat = origin.chat_id.to_string();
        let from = origin.origin_chat_id.to_string();
        let kind = origin.kind.key();
        sqlx::query_file!("src/links/sql/record_origin.sql", message, chat, from, kind)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn forget_origin(&self, message: Uuid) -> Result<(), PersistenceError> {
        let message = message.to_string();
        sqlx::query_file!("src/links/sql/forget_origin.sql", message)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn origin(&self, message: Uuid) -> Result<Option<MessageOrigin>, PersistenceError> {
        let message = message.to_string();
        sqlx::query_file_as!(OriginRow, "src/links/sql/origin.sql", message)
            .fetch_optional(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .map(MessageOrigin::try_from)
            .transpose()
    }

    async fn all_links(&self) -> Result<Vec<ChatLink>, PersistenceError> {
        sqlx::query_file_as!(LinkRow, "src/links/sql/all_links.sql")
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(ChatLink::try_from)
            .collect()
    }

    async fn origins_in_chat(&self, chat: Uuid) -> Result<Vec<MessageOrigin>, PersistenceError> {
        let chat = chat.to_string();
        sqlx::query_file_as!(OriginRow, "src/links/sql/origins_in_chat.sql", chat)
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(MessageOrigin::try_from)
            .collect()
    }

    async fn is_scheduled_run(&self, chat: Uuid) -> Result<bool, PersistenceError> {
        self.chat_is_scheduled(chat).await
    }
}

impl TryFrom<OriginRow> for MessageOrigin {
    type Error = PersistenceError;
    fn try_from(row: OriginRow) -> Result<Self, Self::Error> {
        let parse = |text: &str| Uuid::parse_str(text).map_err(PersistenceError::new);
        Ok(MessageOrigin {
            message_id: parse(&row.message_id)?,
            chat_id: parse(&row.chat_id)?,
            origin_chat_id: parse(&row.origin_chat_id)?,
            kind: OriginKind::from_key(&row.kind).ok_or_else(|| {
                PersistenceError::new(std::io::Error::other("unknown message origin"))
            })?,
        })
    }
}
