use crate::SqliteChatStore;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use smaller_talk_application::{
    AnswerOutcome, ExtensionBinding, ExtensionStore, PersistenceError, RecordOutcome,
    ResolveOutcome,
};
use smaller_talk_domain::*;
use uuid::Uuid;

struct RequestRow {
    thread_id: Option<String>,
    extension_id: String,
    request_id: String,
    chat_id: String,
    kind: String,
    author: String,
    body: String,
    received_at: i64,
    answer: Option<String>,
    answered_at: Option<i64>,
    resolved_at: Option<i64>,
}

fn time(millis: i64) -> Result<DateTime<Utc>, PersistenceError> {
    DateTime::<Utc>::from_timestamp_millis(millis).ok_or_else(|| {
        PersistenceError::new(std::io::Error::other("invalid extension request time"))
    })
}

impl TryFrom<RequestRow> for ExtensionRequest {
    type Error = PersistenceError;
    fn try_from(row: RequestRow) -> Result<Self, Self::Error> {
        Ok(Self {
            thread: row.thread_id,
            extension: row.extension_id,
            chat: Uuid::parse_str(&row.chat_id).map_err(PersistenceError::new)?,
            id: row.request_id,
            kind: RequestKind::from_key(&row.kind).ok_or_else(|| {
                PersistenceError::new(std::io::Error::other("unknown extension request kind"))
            })?,
            author: row.author,
            text: row.body,
            received_at: time(row.received_at)?,
            answer: row.answer,
            answered_at: row.answered_at.map(time).transpose()?,
            resolved_at: row.resolved_at.map(time).transpose()?,
        })
    }
}

async fn project(tx: &mut sqlx::SqliteConnection, chat: &str) -> Result<String, PersistenceError> {
    sqlx::query_file_scalar!("src/extension/sql/project.sql", chat)
        .fetch_one(tx)
        .await
        .map_err(PersistenceError::new)
}

/// The mapping, optional empty chat and first request commit together. Replays reuse
/// the recorded target even after the first event has aged out of request retention.
async fn route_thread(
    tx: &mut sqlx::SqliteConnection,
    extension: &str,
    chat: &str,
    thread: &ExtensionThread,
    at: i64,
) -> Result<(), PersistenceError> {
    let refused = || {
        PersistenceError::new(std::io::Error::other(
            "invalid extension thread destination",
        ))
    };
    let project_id = project(tx, chat).await?;
    let existing = sqlx::query_file!("src/extension/sql/thread.sql", extension, chat, thread.key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
    if let Some(row) = existing {
        let target = row.target_id.ok_or_else(refused)?;
        if (row.created_chat != 0) != thread.destination.is_none()
            || thread
                .destination
                .is_some_and(|id| id.to_string() != target)
            || project(tx, &target).await? != project_id
        {
            return Err(refused());
        }
        return Ok(());
    }
    let target = if let Some(id) = thread.destination {
        let target = id.to_string();
        if project(tx, &target).await? != project_id {
            return Err(refused());
        }
        target
    } else {
        let id = Uuid::new_v4();
        let target = id.to_string();
        sqlx::query_file!("src/chats/sql/start_chat.sql", target, thread.title, at)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        crate::workspace::save_preferences(
            &mut *tx,
            id,
            &ChatPreferences {
                project_id: Some(project_id),
                ..Default::default()
            },
        )
        .await?;
        target
    };
    let created = thread.destination.is_none();
    sqlx::query_file!(
        "src/extension/sql/insert_thread.sql",
        extension,
        chat,
        thread.key,
        target,
        created
    )
    .execute(tx)
    .await
    .map_err(PersistenceError::new)?;
    Ok(())
}

#[async_trait]
impl ExtensionStore for SqliteChatStore {
    async fn record_request(
        &self,
        binding: &ExtensionBinding,
        request: &IncomingRequest,
        at: DateTime<Utc>,
    ) -> Result<RecordOutcome, PersistenceError> {
        let mut tx = self.pool().begin().await.map_err(PersistenceError::new)?;
        let chat = binding.chat.to_string();
        let kind = request.kind.key();
        let at = at.timestamp_millis();
        let thread_id = request.thread.as_ref().map(|t| t.key.as_str());
        let inserted = sqlx::query_file!(
            "src/extension/sql/insert_request.sql",
            binding.id,
            request.id,
            chat,
            kind,
            request.author,
            request.text,
            at,
            thread_id
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected();
        if inserted == 1
            && let Some(thread) = &request.thread
        {
            route_thread(&mut tx, &binding.id, &chat, thread, at).await?;
        }
        let kept = i64::try_from(MAX_KEPT_REQUESTS).unwrap_or(i64::MAX);
        sqlx::query_file!("src/extension/sql/prune.sql", binding.id, chat, kept)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(if inserted == 1 {
            RecordOutcome::Stored
        } else {
            RecordOutcome::Duplicate
        })
    }

    async fn request(
        &self,
        binding: &ExtensionBinding,
        id: &str,
    ) -> Result<Option<ExtensionRequest>, PersistenceError> {
        let chat = binding.chat.to_string();
        sqlx::query_file_as!(
            RequestRow,
            "src/extension/sql/request.sql",
            binding.id,
            chat,
            id
        )
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .map(ExtensionRequest::try_from)
        .transpose()
    }

    async fn record_answer(
        &self,
        binding: &ExtensionBinding,
        id: &str,
        answer: &str,
        at: DateTime<Utc>,
    ) -> Result<AnswerOutcome, PersistenceError> {
        let at = at.timestamp_millis();
        let chat = binding.chat.to_string();
        let changed = sqlx::query_file!(
            "src/extension/sql/record_answer.sql",
            answer,
            at,
            binding.id,
            chat,
            id
        )
        .execute(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .rows_affected();
        if changed == 1 {
            return Ok(AnswerOutcome::Recorded);
        }
        Ok(if self.request(binding, id).await?.is_some() {
            AnswerOutcome::NotOpen
        } else {
            AnswerOutcome::Unknown
        })
    }

    async fn resolve(
        &self,
        binding: &ExtensionBinding,
        id: &str,
        at: DateTime<Utc>,
    ) -> Result<ResolveOutcome, PersistenceError> {
        let at = at.timestamp_millis();
        let chat = binding.chat.to_string();
        let changed = sqlx::query_file!("src/extension/sql/resolve.sql", at, binding.id, chat, id)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .rows_affected();
        if changed == 1 {
            return Ok(ResolveOutcome::Resolved);
        }
        Ok(match self.request(binding, id).await? {
            None => ResolveOutcome::Unknown,
            Some(request) if request.state() == RequestState::Resolved => {
                ResolveOutcome::AlreadyResolved
            }
            Some(_) => ResolveOutcome::NotAnswered,
        })
    }

    async fn requests(
        &self,
        binding: &ExtensionBinding,
        limit: u32,
        dedicated: Option<Uuid>,
    ) -> Result<Vec<ExtensionRequest>, PersistenceError> {
        let chat = binding.chat.to_string();
        let limit = i64::from(limit);
        let target = dedicated.map(|id| id.to_string());
        sqlx::query_file_as!(
            RequestRow,
            "src/extension/sql/requests.sql",
            binding.id,
            chat,
            limit,
            target
        )
        .fetch_all(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .into_iter()
        .map(ExtensionRequest::try_from)
        .collect()
    }

    async fn unacknowledged(
        &self,
        binding: &ExtensionBinding,
    ) -> Result<Vec<(String, String)>, PersistenceError> {
        let chat = binding.chat.to_string();
        Ok(
            sqlx::query_file!("src/extension/sql/unacknowledged.sql", binding.id, chat)
                .fetch_all(self.pool())
                .await
                .map_err(PersistenceError::new)?
                .into_iter()
                .map(|row| (row.request_id, row.answer))
                .collect(),
        )
    }

    async fn open_questions(&self, binding: &ExtensionBinding) -> Result<usize, PersistenceError> {
        let chat = binding.chat.to_string();
        let count =
            sqlx::query_file_scalar!("src/extension/sql/open_questions.sql", binding.id, chat)
                .fetch_one(self.pool())
                .await
                .map_err(PersistenceError::new)?;
        usize::try_from(count).map_err(PersistenceError::new)
    }
}
