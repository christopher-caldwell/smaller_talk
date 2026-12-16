use crate::SqliteChatStore;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use smaller_talk_application::{PersistenceError, ScheduleStore};
use smaller_talk_domain::*;
use uuid::Uuid;

fn invalid(what: &'static str) -> PersistenceError {
    PersistenceError::new(std::io::Error::other(what))
}

fn time(millis: i64) -> Result<DateTime<Utc>, PersistenceError> {
    DateTime::<Utc>::from_timestamp_millis(millis).ok_or_else(|| invalid("invalid schedule time"))
}

fn id(text: &str) -> Result<Uuid, PersistenceError> {
    Uuid::parse_str(text).map_err(PersistenceError::new)
}

/// An enum stored as its serde name, such as `codex` or `full_access`.
fn key<T: Serialize>(value: &T) -> Result<String, PersistenceError> {
    match serde_json::to_value(value).map_err(PersistenceError::new)? {
        serde_json::Value::String(text) => Ok(text),
        _ => Err(invalid("not a unit variant")),
    }
}

fn from_key<T: DeserializeOwned>(text: &str) -> Result<T, PersistenceError> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .map_err(PersistenceError::new)
}

struct ScheduleRow {
    id: String,
    title: String,
    prompt: String,
    project_id: Option<String>,
    provider: String,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: String,
    cadence: String,
    enabled: i64,
    next_due_at: Option<i64>,
    keep_runs: i64,
    deadline_minutes: i64,
    created_at: i64,
}

impl TryFrom<ScheduleRow> for Schedule {
    type Error = PersistenceError;
    fn try_from(row: ScheduleRow) -> Result<Self, Self::Error> {
        let provider: Provider = from_key(&row.provider)?;
        let mode: PermissionMode = from_key(&row.permission_mode)?;
        Ok(Schedule {
            id: id(&row.id)?,
            title: row.title,
            prompt: row.prompt,
            project_id: row.project_id,
            execution: ExecutionSettings {
                provider,
                model: row.model,
                effort: row.effort,
                plan_mode: false,
                permissions: [(provider, mode)].into(),
            },
            cadence: serde_json::from_str(&row.cadence).map_err(PersistenceError::new)?,
            enabled: row.enabled != 0,
            next_due_at: row.next_due_at.map(time).transpose()?,
            keep_runs: u32::try_from(row.keep_runs).map_err(PersistenceError::new)?,
            deadline_minutes: u32::try_from(row.deadline_minutes).map_err(PersistenceError::new)?,
            created_at: time(row.created_at)?,
        })
    }
}

struct RunRow {
    id: String,
    schedule_id: String,
    chat_id: Option<String>,
    due_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    outcome: Option<String>,
    detail: Option<String>,
}

impl TryFrom<RunRow> for ScheduleRun {
    type Error = PersistenceError;
    fn try_from(row: RunRow) -> Result<Self, Self::Error> {
        Ok(ScheduleRun {
            id: id(&row.id)?,
            schedule_id: id(&row.schedule_id)?,
            chat_id: row.chat_id.as_deref().map(id).transpose()?,
            due_at: time(row.due_at)?,
            started_at: row.started_at.map(time).transpose()?,
            finished_at: row.finished_at.map(time).transpose()?,
            outcome: row
                .outcome
                .as_deref()
                .map(|key| RunOutcome::from_key(key).ok_or_else(|| invalid("unknown run outcome")))
                .transpose()?,
            detail: row.detail,
        })
    }
}

struct ScheduledChatRow {
    chat_id: String,
    schedule_id: String,
    title: String,
}

impl TryFrom<ScheduledChatRow> for ScheduledChat {
    type Error = PersistenceError;
    fn try_from(row: ScheduledChatRow) -> Result<Self, Self::Error> {
        Ok(ScheduledChat {
            chat_id: id(&row.chat_id)?,
            schedule_id: id(&row.schedule_id)?,
            schedule_title: row.title,
        })
    }
}

#[async_trait]
impl ScheduleStore for SqliteChatStore {
    async fn list_schedules(&self) -> Result<Vec<Schedule>, PersistenceError> {
        sqlx::query_file_as!(ScheduleRow, "src/schedules/sql/list_schedules.sql")
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(Schedule::try_from)
            .collect()
    }

    async fn find_schedule(&self, id: Uuid) -> Result<Option<Schedule>, PersistenceError> {
        let id = id.to_string();
        sqlx::query_file_as!(ScheduleRow, "src/schedules/sql/find_schedule.sql", id)
            .fetch_optional(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .map(Schedule::try_from)
            .transpose()
    }

    async fn save_schedule(&self, schedule: &Schedule) -> Result<(), PersistenceError> {
        let id = schedule.id.to_string();
        let execution = &schedule.execution;
        let provider = key(&execution.provider)?;
        let mode = key(&execution.permission_mode())?;
        let cadence = serde_json::to_string(&schedule.cadence).map_err(PersistenceError::new)?;
        let enabled = i64::from(schedule.enabled);
        let next = schedule.next_due_at.map(|t| t.timestamp_millis());
        let keep = i64::from(schedule.keep_runs);
        let deadline = i64::from(schedule.deadline_minutes);
        let created = schedule.created_at.timestamp_millis();
        sqlx::query_file!(
            "src/schedules/sql/save_schedule.sql",
            id,
            schedule.title,
            schedule.prompt,
            schedule.project_id,
            provider,
            execution.model,
            execution.effort,
            mode,
            cadence,
            enabled,
            next,
            keep,
            deadline,
            created
        )
        .execute(self.pool())
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn delete_schedule(&self, id: Uuid) -> Result<(), PersistenceError> {
        let id = id.to_string();
        sqlx::query_file!("src/schedules/sql/delete_schedule.sql", id)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn set_next_due(
        &self,
        id: Uuid,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<(), PersistenceError> {
        let id = id.to_string();
        let next = next_due_at.map(|t| t.timestamp_millis());
        sqlx::query_file!("src/schedules/sql/set_next_due.sql", next, id)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn insert_run(&self, run: &ScheduleRun) -> Result<(), PersistenceError> {
        let id = run.id.to_string();
        let schedule = run.schedule_id.to_string();
        let chat = run.chat_id.map(|c| c.to_string());
        let due = run.due_at.timestamp_millis();
        let started = run.started_at.map(|t| t.timestamp_millis());
        let finished = run.finished_at.map(|t| t.timestamp_millis());
        let outcome = run.outcome.map(RunOutcome::key);
        sqlx::query_file!(
            "src/schedules/sql/insert_run.sql",
            id,
            schedule,
            chat,
            due,
            started,
            finished,
            outcome,
            run.detail
        )
        .execute(self.pool())
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn set_run_chat(&self, run: Uuid, chat: Uuid) -> Result<(), PersistenceError> {
        let run = run.to_string();
        let chat = chat.to_string();
        sqlx::query_file!("src/schedules/sql/set_run_chat.sql", chat, run)
            .execute(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn finish_run(
        &self,
        run: Uuid,
        outcome: RunOutcome,
        finished_at: DateTime<Utc>,
        detail: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let run = run.to_string();
        let outcome = outcome.key();
        let finished = finished_at.timestamp_millis();
        sqlx::query_file!(
            "src/schedules/sql/finish_run.sql",
            outcome,
            finished,
            detail,
            run
        )
        .execute(self.pool())
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn runs_of(
        &self,
        schedule: Uuid,
        limit: Option<u32>,
    ) -> Result<Vec<ScheduleRun>, PersistenceError> {
        let schedule = schedule.to_string();
        let limit = limit.map_or(-1, i64::from);
        sqlx::query_file_as!(RunRow, "src/schedules/sql/runs_of.sql", schedule, limit)
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(ScheduleRun::try_from)
            .collect()
    }

    async fn older_chats(&self, schedule: Uuid, keep: u32) -> Result<Vec<Uuid>, PersistenceError> {
        let schedule = schedule.to_string();
        sqlx::query_file_scalar!("src/schedules/sql/older_chats.sql", schedule, keep)
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|chat| id(chat))
            .collect()
    }

    async fn interrupt_unfinished(&self, at: DateTime<Utc>) -> Result<u64, PersistenceError> {
        let at = at.timestamp_millis();
        Ok(
            sqlx::query_file!("src/schedules/sql/interrupt_unfinished.sql", at)
                .execute(self.pool())
                .await
                .map_err(PersistenceError::new)?
                .rows_affected(),
        )
    }

    async fn scheduled_chats(&self) -> Result<Vec<ScheduledChat>, PersistenceError> {
        sqlx::query_file_as!(ScheduledChatRow, "src/schedules/sql/scheduled_chats.sql")
            .fetch_all(self.pool())
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(ScheduledChat::try_from)
            .collect()
    }

    async fn scheduled_chat(&self, chat: Uuid) -> Result<Option<ScheduledChat>, PersistenceError> {
        let chat = chat.to_string();
        sqlx::query_file_as!(
            ScheduledChatRow,
            "src/schedules/sql/scheduled_chat.sql",
            chat
        )
        .fetch_optional(self.pool())
        .await
        .map_err(PersistenceError::new)?
        .map(ScheduledChat::try_from)
        .transpose()
    }

    async fn user_messages_in(&self, chat: Uuid) -> Result<u64, PersistenceError> {
        let chat = chat.to_string();
        let count = sqlx::query_file_scalar!("src/schedules/sql/user_messages_in.sql", chat)
            .fetch_one(self.pool())
            .await
            .map_err(PersistenceError::new)?;
        u64::try_from(count).map_err(PersistenceError::new)
    }
}

impl SqliteChatStore {
    pub(crate) async fn chat_is_scheduled(&self, chat: Uuid) -> Result<bool, PersistenceError> {
        let chat = chat.to_string();
        sqlx::query_file_scalar!("src/schedules/sql/is_scheduled_run.sql", chat)
            .fetch_one(self.pool())
            .await
            .map_err(PersistenceError::new)
    }
}
