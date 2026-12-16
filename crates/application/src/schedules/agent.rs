//! The schedule tools an agent uses from a chat: list, create, change, turn on or off, delete
//! and run now.
//!
//! Every change asks the user first, in the calling chat, whatever its permission mode. A
//! schedule is a turn nobody watches that keeps coming back, so a prompt that was steered by
//! something the agent read must not be able to make one silently. The provider's own prompt
//! is skipped for these tools (it would be a second card, and Full access has none); the app
//! asks through [`AppApprovals`] instead.
use crate::*;
use std::time::Duration;

/// What a schedule tool reports to the agent. Every text is written for it.
#[derive(Debug, Error)]
pub enum ScheduleToolError {
    #[error("{0}")]
    Refused(String),
    #[error("The user declined. Nothing was changed; do not ask again unless they want it.")]
    Declined,
    #[error("Nothing was changed: {0}")]
    NotAsked(#[from] AppApprovalError),
    #[error("Schedule storage failed: {0}")]
    Storage(#[from] PersistenceError),
}

impl From<ScheduleError> for ScheduleToolError {
    fn from(error: ScheduleError) -> Self {
        match error {
            ScheduleError::Invalid(text) => Self::Refused(text),
            ScheduleError::Storage(error) => Self::Storage(error),
        }
    }
}

fn refused(text: impl Into<String>) -> ScheduleToolError {
    ScheduleToolError::Refused(text.into())
}

/// Which schedule tools a chat is offered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleToolAccess {
    /// The setting is off.
    None,
    /// A chat a schedule started may look, but not change: one firing must not make more.
    ReadOnly,
    All,
}

/// A new schedule as the agent describes it. Provider, model and effort default to the
/// calling chat's; the folder and permission mode are always the calling chat's.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NewScheduleInput {
    pub title: String,
    pub prompt: String,
    pub cadence: Cadence,
    pub provider: Option<Provider>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub keep_runs: Option<u32>,
    pub deadline_minutes: Option<u32>,
}

/// The parts of a schedule the agent wants changed; `None` keeps the current value.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScheduleChanges {
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub cadence: Option<Cadence>,
    pub provider: Option<Provider>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub keep_runs: Option<u32>,
    pub deadline_minutes: Option<u32>,
}

impl ScheduleChanges {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A schedule as the agent sees it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleListing {
    pub summary: ScheduleSummary,
    pub folder: String,
    pub next_due: Option<String>,
}

pub struct ScheduleToolPorts {
    pub scheduler: Arc<SchedulerService>,
    pub settings: Arc<dyn SettingsQueries>,
    pub workspace: Arc<dyn WorkspaceQueries>,
    pub chats: Arc<dyn ChatQueries>,
    pub conversation: Arc<ConversationService>,
    pub approvals: Arc<AppApprovals>,
}

pub struct ScheduleToolService {
    ports: ScheduleToolPorts,
}

impl ScheduleToolService {
    pub fn new(ports: ScheduleToolPorts) -> Self {
        Self { ports }
    }

    pub async fn access(&self, caller: Uuid) -> Result<ScheduleToolAccess, ScheduleToolError> {
        if !self
            .ports
            .settings
            .app_settings()
            .await?
            .scheduled_tasks_enabled
        {
            return Ok(ScheduleToolAccess::None);
        }
        Ok(if self.is_run(caller).await? {
            ScheduleToolAccess::ReadOnly
        } else {
            ScheduleToolAccess::All
        })
    }

    async fn is_run(&self, caller: Uuid) -> Result<bool, ScheduleToolError> {
        Ok(self.ports.scheduler.scheduled_chat(caller).await?.is_some())
    }

    async fn require_enabled(&self) -> Result<AppSettings, ScheduleToolError> {
        let settings = self.ports.settings.app_settings().await?;
        if !settings.scheduled_tasks_enabled {
            return Err(refused("Scheduled tasks are turned off in Settings."));
        }
        Ok(settings)
    }

    /// The caller's settings, once it is allowed to change schedules.
    async fn may_change(
        &self,
        caller: Uuid,
    ) -> Result<(AppSettings, ChatPreferences), ScheduleToolError> {
        let settings = self.require_enabled().await?;
        let chat = self
            .ports
            .chats
            .find_chat(caller)
            .await?
            .ok_or_else(|| refused("This chat no longer exists."))?;
        if chat.archived_at.is_some() {
            return Err(refused("This chat is archived."));
        }
        if self.is_run(caller).await? {
            return Err(refused(
                "A chat started by a schedule cannot change schedules. Say in your answer what should change; the user can do it in Settings.",
            ));
        }
        let preferences = self.ports.workspace.preferences(caller).await?;
        if preferences.execution.plan_mode {
            return Err(refused(
                "Schedules cannot be changed in Plan mode. Include it in your plan instead; the user decides when to leave Plan mode.",
            ));
        }
        Ok((settings, preferences))
    }

    async fn existing(&self, id: Uuid) -> Result<Schedule, ScheduleToolError> {
        self.ports.scheduler.find(id).await?.ok_or_else(|| {
            refused(format!(
                "No schedule has the id {id}. Use list_schedules to see them."
            ))
        })
    }

    pub async fn list(&self) -> Result<Vec<ScheduleListing>, ScheduleToolError> {
        self.require_enabled().await?;
        let projects = self.ports.workspace.list_projects().await?;
        Ok(self
            .ports
            .scheduler
            .summaries()
            .await?
            .into_iter()
            .map(|summary| ScheduleListing {
                folder: folder_name(&projects, summary.schedule.project_id.as_deref()),
                next_due: summary
                    .schedule
                    .next_due_at
                    .map(|at| self.ports.scheduler.stamp(at)),
                summary,
            })
            .collect())
    }

    pub async fn create(
        &self,
        caller: Uuid,
        input: NewScheduleInput,
    ) -> Result<Schedule, ScheduleToolError> {
        let (settings, preferences) = self.may_change(caller).await?;
        let execution = self
            .execution(
                &preferences.execution,
                input.provider,
                input.model,
                input.effort,
                &settings,
            )
            .await?;
        let schedule = checked(Schedule {
            id: Uuid::new_v4(),
            title: input.title,
            prompt: input.prompt,
            project_id: preferences.project_id,
            execution,
            cadence: input.cadence,
            enabled: true,
            next_due_at: None,
            keep_runs: input.keep_runs.unwrap_or(DEFAULT_KEEP_RUNS),
            deadline_minutes: input.deadline_minutes.unwrap_or(DEFAULT_DEADLINE_MINUTES),
            created_at: Utc::now().trunc_subsecs(3),
        })?;
        let mut fields = vec![
            field("Title", &schedule.title),
            field("Repeat", schedule.cadence.label()),
            field("Prompt", &schedule.prompt),
        ];
        fields.extend(self.how_fields(&schedule).await?);
        let card = presentation(
            fields,
            Some(unattended_warning(&schedule.execution)),
            "Create schedule",
            &schedule,
        );
        self.confirm(caller, "Create a schedule?", card).await?;
        Ok(self.ports.scheduler.save(schedule).await?)
    }

    pub async fn update(
        &self,
        caller: Uuid,
        id: Uuid,
        changes: ScheduleChanges,
    ) -> Result<Schedule, ScheduleToolError> {
        let (settings, _) = self.may_change(caller).await?;
        if changes.is_empty() {
            return Err(refused("Name at least one thing to change."));
        }
        let current = self.existing(id).await?;
        let mut next = current.clone();
        if let Some(title) = changes.title {
            next.title = title;
        }
        if let Some(prompt) = changes.prompt {
            next.prompt = prompt;
        }
        if let Some(cadence) = changes.cadence {
            next.cadence = cadence;
        }
        if let Some(keep_runs) = changes.keep_runs {
            next.keep_runs = keep_runs;
        }
        if let Some(deadline) = changes.deadline_minutes {
            next.deadline_minutes = deadline;
        }
        if changes.provider.is_some() || changes.model.is_some() || changes.effort.is_some() {
            // The schedule's own permission mode is kept, never raised to the caller's.
            next.execution = self
                .execution(
                    &current.execution,
                    changes.provider,
                    changes.model,
                    changes.effort,
                    &settings,
                )
                .await?;
        }
        let next = checked(next)?;
        let mut fields = vec![field("Schedule", &current.title)];
        if next.title != current.title {
            fields.push(field("New title", &next.title));
        }
        if next.cadence != current.cadence {
            fields.push(field(
                "Repeat",
                format!("{} → {}", current.cadence.label(), next.cadence.label()),
            ));
        }
        if next.prompt != current.prompt {
            fields.push(field("New prompt", &next.prompt));
        }
        if next.execution != current.execution
            || next.keep_runs != current.keep_runs
            || next.deadline_minutes != current.deadline_minutes
        {
            let current_how = self.how_fields(&current).await?;
            for (before, after) in current_how.iter().zip(self.how_fields(&next).await?) {
                if before.value != after.value {
                    fields.push(field(
                        &after.label,
                        format!("{} → {}", before.value, after.value),
                    ));
                }
            }
        }
        if fields.len() == 1 {
            return Err(refused(
                "Those values are what the schedule already has. Nothing was changed.",
            ));
        }
        let warning =
            (next.execution != current.execution).then(|| unattended_warning(&next.execution));
        let card = presentation(fields, warning, "Save changes", &next);
        self.confirm(caller, "Change a schedule?", card).await?;
        Ok(self.ports.scheduler.save(next).await?)
    }

    pub async fn set_enabled(
        &self,
        caller: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> Result<Schedule, ScheduleToolError> {
        self.may_change(caller).await?;
        let schedule = self.existing(id).await?;
        if schedule.enabled == enabled {
            return Err(refused(format!(
                "Schedule \"{}\" is already {}.",
                schedule.title,
                if enabled { "on" } else { "off" }
            )));
        }
        let (title, allow) = if enabled {
            ("Turn a schedule on?", "Turn on")
        } else {
            ("Turn a schedule off?", "Turn off")
        };
        let mut fields = vec![
            field("Schedule", &schedule.title),
            field("Repeat", schedule.cadence.label()),
        ];
        if enabled {
            fields.push(field(
                "Next run",
                self.ports
                    .scheduler
                    .stamp(self.ports.scheduler.next_due(&schedule.cadence)),
            ));
            fields.extend(self.how_fields(&schedule).await?);
        }
        let warning = enabled.then(|| unattended_warning(&schedule.execution));
        let card = presentation(fields, warning, allow, &schedule);
        self.confirm(caller, title, card).await?;
        Ok(self
            .ports
            .scheduler
            .save(Schedule {
                enabled,
                ..schedule
            })
            .await?)
    }

    pub async fn delete(&self, caller: Uuid, id: Uuid) -> Result<Schedule, ScheduleToolError> {
        self.may_change(caller).await?;
        let schedule = self.existing(id).await?;
        let card = presentation(
            vec![
                field("Schedule", &schedule.title),
                field("Repeat", schedule.cadence.label()),
            ],
            Some("Its run history is deleted. The chats its runs made are kept.".into()),
            "Delete schedule",
            &schedule,
        );
        self.confirm(caller, "Delete a schedule?", card).await?;
        self.ports.scheduler.delete(id).await?;
        Ok(schedule)
    }

    pub async fn run_now(&self, caller: Uuid, id: Uuid) -> Result<Schedule, ScheduleToolError> {
        self.may_change(caller).await?;
        let schedule = self.existing(id).await?;
        let mut fields = vec![field("Schedule", &schedule.title)];
        fields.extend(self.how_fields(&schedule).await?);
        let card = presentation(
            fields,
            Some(format!(
                "Starts a new chat now with the schedule's prompt. Its next timed run is unchanged. {}",
                unattended_warning(&schedule.execution)
            )),
            "Run now",
            &schedule,
        );
        self.confirm(caller, "Run a schedule now?", card).await?;
        self.ports.scheduler.run_now(id).await?;
        Ok(schedule)
    }

    async fn confirm(
        &self,
        caller: Uuid,
        title: &str,
        presentation: ApprovalPresentation,
    ) -> Result<(), ScheduleToolError> {
        DiagnosticEvent::new("schedules", "agent_asked")
            .chat(caller)
            .fact("action", presentation.allow_label.clone())
            .record();
        let approved = self
            .ports
            .approvals
            .ask(caller, title, presentation)
            .await?;
        DiagnosticEvent::new("schedules", "agent_answered")
            .chat(caller)
            .fact("approved", approved)
            .record();
        if approved {
            Ok(())
        } else {
            Err(ScheduleToolError::Declined)
        }
    }

    async fn execution(
        &self,
        base: &ExecutionSettings,
        provider: Option<Provider>,
        model: Option<String>,
        effort: Option<String>,
        settings: &AppSettings,
    ) -> Result<ExecutionSettings, ScheduleToolError> {
        let choice = StartLinkedChatInput {
            provider,
            model,
            effort,
            ..Default::default()
        };
        derived_settings(&self.ports.conversation, base, &choice, settings)
            .await
            .map_err(refused)
    }

    /// Folder, model and permissions, in the user's terms, and what it keeps.
    async fn how_fields(
        &self,
        schedule: &Schedule,
    ) -> Result<Vec<ApprovalField>, ScheduleToolError> {
        let projects = self.ports.workspace.list_projects().await?;
        let execution = &schedule.execution;
        let mut model = execution.provider.label().to_owned();
        if let Some(id) = &execution.model {
            let label = tokio::time::timeout(
                Duration::from_secs(3),
                self.ports.conversation.capabilities(execution.provider),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|caps| caps.models.into_iter().find(|m| m.id == *id))
            .map_or_else(|| id.clone(), |m| m.label);
            model = format!("{model}, {label}");
        }
        if let Some(effort) = &execution.effort {
            model = format!("{model}, {effort} effort");
        }
        Ok(vec![
            field(
                "Folder",
                folder_name(&projects, schedule.project_id.as_deref()),
            ),
            field("Model", model),
            field("Permissions", execution.permission_mode().label()),
            field(
                "Limits",
                format!(
                    "Keeps the last {} runs, stops a run after {} minutes",
                    schedule.keep_runs, schedule.deadline_minutes
                ),
            ),
        ])
    }
}

pub(crate) fn folder_name(projects: &[Project], project: Option<&str>) -> String {
    project
        .and_then(|id| projects.iter().find(|p| p.id.to_string() == id))
        .map_or_else(
            || "The folder Smaller Talk was launched in".to_owned(),
            |project| project.name.clone(),
        )
}

fn field(label: &str, value: impl Into<String>) -> ApprovalField {
    ApprovalField {
        label: label.into(),
        value: value.into(),
        monospace: false,
    }
}

fn unattended_warning(execution: &ExecutionSettings) -> String {
    let mode = execution.permission_mode();
    let mut text = format!(
        "Each run is a model turn nobody watches, with {} permissions.",
        mode.label()
    );
    if matches!(
        mode,
        PermissionMode::ProviderDefault | PermissionMode::Supervised | PermissionMode::AcceptEdits
    ) {
        text.push_str(
            " A run that stops for an approval waits, unseen, until its deadline and is then stopped.",
        );
    }
    text
}

fn presentation(
    fields: Vec<ApprovalField>,
    explanation: Option<String>,
    allow: &str,
    schedule: &Schedule,
) -> ApprovalPresentation {
    ApprovalPresentation {
        action: ApprovalAction::Tool,
        fields,
        explanation,
        raw_arguments: serde_json::to_string_pretty(&serde_json::json!({
            "id": schedule.id,
            "title": schedule.title,
            "prompt": schedule.prompt,
            "repeat": schedule.cadence,
            "project_id": schedule.project_id,
            "provider": schedule.execution.provider.key(),
            "model": schedule.execution.model,
            "effort": schedule.execution.effort,
            "permissions": schedule.execution.permission_mode(),
            "keep_runs": schedule.keep_runs,
            "deadline_minutes": schedule.deadline_minutes,
        }))
        .unwrap_or_default(),
        allow_label: allow.into(),
        linked_chat: None,
    }
}
