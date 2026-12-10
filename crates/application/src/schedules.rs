//! Scheduled tasks: runs a saved prompt as a new chat at the times its cadence names, while
//! the app is open and the setting is on.
//!
//! One task does the timing. It sleeps until the next due time or run deadline, in steps of
//! at most a minute, and compares wall-clock time after each step, since Tokio timers do not
//! advance while the Mac sleeps. With the setting off or no schedule enabled it holds no timer
//! at all and waits to be woken. One run is started at a time; a run that waits for the user
//! gives up its place. Missed runs are recorded, never caught up.
mod agent;
mod watch;
pub use agent::*;

use crate::*;
use async_trait::async_trait;
use chrono::{DateTime, Duration as TimeDelta, SubsecRound, Utc};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use thiserror::Error;
use tokio::sync::{Notify, mpsc};
use uuid::Uuid;

/// The longest the scheduler sleeps before it looks at the wall clock again.
pub const SCHEDULER_STEP: Duration = Duration::from_secs(60);
/// A run found later than this after its due time was missed (the app was closed or the Mac
/// asleep) and is recorded as missed instead of started.
pub const MISSED_AFTER: Duration = Duration::from_secs(120);

#[async_trait]
pub trait ScheduleStore: Send + Sync {
    async fn list_schedules(&self) -> Result<Vec<Schedule>, PersistenceError>;
    async fn find_schedule(&self, id: Uuid) -> Result<Option<Schedule>, PersistenceError>;
    /// Insert or replace a schedule.
    async fn save_schedule(&self, schedule: &Schedule) -> Result<(), PersistenceError>;
    async fn delete_schedule(&self, id: Uuid) -> Result<(), PersistenceError>;
    async fn set_next_due(
        &self,
        id: Uuid,
        next_due_at: Option<DateTime<Utc>>,
    ) -> Result<(), PersistenceError>;
    async fn insert_run(&self, run: &ScheduleRun) -> Result<(), PersistenceError>;
    async fn set_run_chat(&self, run: Uuid, chat: Uuid) -> Result<(), PersistenceError>;
    async fn finish_run(
        &self,
        run: Uuid,
        outcome: RunOutcome,
        finished_at: DateTime<Utc>,
        detail: Option<&str>,
    ) -> Result<(), PersistenceError>;
    /// A schedule's runs, newest first.
    async fn runs_of(&self, schedule: Uuid) -> Result<Vec<ScheduleRun>, PersistenceError>;
    /// Record every run that has no outcome as interrupted; how many there were.
    async fn interrupt_unfinished(&self, at: DateTime<Utc>) -> Result<u64, PersistenceError>;
    /// Every chat a schedule started that still exists.
    async fn scheduled_chats(&self) -> Result<Vec<ScheduledChat>, PersistenceError>;
    async fn scheduled_chat(&self, chat: Uuid) -> Result<Option<ScheduledChat>, PersistenceError>;
    /// User-role messages in a chat. A run's chat has one, its prompt, until the user writes.
    async fn user_messages_in(&self, chat: Uuid) -> Result<u64, PersistenceError>;
}

/// The wall clock, the time zone and sleeping, so tests control time.
#[async_trait]
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    async fn sleep(&self, duration: Duration);
    /// When `cadence` is next due strictly after `after`, read in the local time zone.
    fn next_due(&self, cadence: &Cadence, after: DateTime<Utc>) -> DateTime<Utc>;
    /// A short local date and time for a run chat's title.
    fn stamp(&self, at: DateTime<Utc>) -> String;
}

/// The system clock and time zone. The zone is read at each computation, so a change takes
/// effect at the next one.
pub struct SystemClock;

#[async_trait]
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
    fn next_due(&self, cadence: &Cadence, after: DateTime<Utc>) -> DateTime<Utc> {
        cadence.next_due(after, &chrono::Local)
    }
    fn stamp(&self, at: DateTime<Utc>) -> String {
        at.with_timezone(&chrono::Local)
            .format("%b %-d, %H:%M")
            .to_string()
    }
}

#[derive(Debug, Error)]
pub enum ScheduleError {
    /// The text is written for the user.
    #[error("{0}")]
    Invalid(String),
    #[error("Schedule storage failed: {0}")]
    Storage(#[from] PersistenceError),
}

fn invalid(text: impl Into<String>) -> ScheduleError {
    ScheduleError::Invalid(text.into())
}

/// What the desktop must learn about, since these chats were not created by its own actions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScheduleEvent {
    RunStarted(Box<StartedRun>),
    /// Retention deleted an old run's chat.
    ChatDeleted(Uuid),
    /// A schedule or one of its runs changed.
    Changed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartedRun {
    pub chat: Chat,
    pub preferences: ChatPreferences,
    pub schedule: ScheduledChat,
}

/// A schedule with what the settings tab shows about its runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleSummary {
    pub schedule: Schedule,
    pub last_run: Option<ScheduleRun>,
    /// A run is going, or waiting for its turn to start.
    pub busy: bool,
}

/// What to do with a schedule whose due time has come.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DueAction {
    NotYet,
    Start,
    /// Too late: the app was closed or the Mac asleep.
    Missed,
    /// Its previous run is still going.
    Skip,
}

pub(crate) fn due_action(due: DateTime<Utc>, now: DateTime<Utc>, busy: bool) -> DueAction {
    if due > now {
        DueAction::NotYet
    } else if (now - due).to_std().unwrap_or_default() > MISSED_AFTER {
        DueAction::Missed
    } else if busy {
        DueAction::Skip
    } else {
        DueAction::Start
    }
}

/// A run chat's title. A second run of a schedule in the same minute gets " (2)", and so on,
/// so the two chats can be told apart; `last` is the schedule's previous title and its count.
pub(crate) fn run_title(base: String, last: Option<&(String, u32)>) -> (String, u32) {
    match last {
        Some((previous, count)) if *previous == base => {
            let count = count + 1;
            (format!("{base} ({count})"), count)
        }
        _ => (base, 1),
    }
}

/// How long to sleep before looking at the clock again: until `until`, at most one step.
/// `None` means nothing is waiting on time, so no timer is needed.
pub(crate) fn sleep_step(until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<Duration> {
    let until = until?;
    Some(
        (until - now)
            .to_std()
            .unwrap_or_default()
            .min(SCHEDULER_STEP),
    )
}

struct ActiveRun {
    run: Uuid,
    schedule: Uuid,
    deadline: DateTime<Utc>,
    waiting: bool,
    timed_out: bool,
}

struct PendingRun {
    schedule: Uuid,
    due_at: DateTime<Utc>,
}

#[derive(Default)]
struct State {
    /// Runs whose chat has a turn going, by chat.
    active: HashMap<Uuid, ActiveRun>,
    /// Runs due but not started, since another run holds the place.
    pending: VecDeque<PendingRun>,
    /// The setting at the last look; `None` before the first.
    was_enabled: Option<bool>,
    /// Each schedule's last run title before any suffix, and how many runs used it.
    titles: HashMap<Uuid, (String, u32)>,
}

impl State {
    fn busy(&self, schedule: Uuid) -> bool {
        self.active.values().any(|run| run.schedule == schedule)
            || self.pending.iter().any(|run| run.schedule == schedule)
    }
}

pub struct SchedulerPorts {
    pub store: Arc<dyn ScheduleStore>,
    pub settings: Arc<dyn SettingsQueries>,
    pub workspace: Arc<dyn WorkspaceQueries>,
    pub chats: Arc<ChatService>,
    pub queue: QueueCoordinator,
    pub clock: Arc<dyn Clock>,
    /// The folder a run without a project uses.
    pub launch_folder: PathBuf,
}

pub struct SchedulerService {
    ports: SchedulerPorts,
    events: mpsc::UnboundedSender<ScheduleEvent>,
    state: std::sync::Mutex<State>,
    /// One look at the clock, or one finished run, is handled at a time.
    work: tokio::sync::Mutex<()>,
    wake: Notify,
    observations: std::sync::OnceLock<mpsc::UnboundedSender<watch::Observation>>,
}

impl SchedulerService {
    pub fn new(ports: SchedulerPorts, events: mpsc::UnboundedSender<ScheduleEvent>) -> Self {
        Self {
            ports,
            events,
            state: Default::default(),
            work: Default::default(),
            wake: Notify::new(),
            observations: Default::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn now(&self) -> DateTime<Utc> {
        self.ports.clock.now().trunc_subsecs(3)
    }

    fn changed(&self) {
        let _ = self.events.send(ScheduleEvent::Changed);
    }

    /// Record runs cut short by quitting as interrupted. Call once at startup, before `start`.
    /// They are not retried.
    pub async fn recover(&self) -> Result<u64, PersistenceError> {
        let count = self.ports.store.interrupt_unfinished(self.now()).await?;
        if count > 0 {
            DiagnosticEvent::new("schedules", "runs_interrupted")
                .fact("count", count)
                .record();
        }
        Ok(count)
    }

    /// Start the timing task. Call once, inside the runtime, after the queue coordinator.
    pub fn start(self: &Arc<Self>) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                let step = service.tick().await;
                match step {
                    Some(step) => {
                        tokio::select! {
                            () = service.ports.clock.sleep(step) => {}
                            () = service.wake.notified() => {}
                        }
                    }
                    // Nothing is due: no timer until a schedule or the setting changes.
                    None => service.wake.notified().await,
                }
            }
        });
    }

    /// Look at the clock again now, after a schedule or the setting changed.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Look at the clock once: record missed runs, queue and start due runs, stop runs past
    /// their deadline. Returns how long to sleep before the next look, or `None` when nothing
    /// is waiting on time.
    pub async fn tick(&self) -> Option<Duration> {
        let _one = self.work.lock().await;
        match self.look().await {
            Ok(step) => step,
            Err(error) => {
                DiagnosticEvent::new("schedules", "tick_failed")
                    .detail(error_chain(&error))
                    .record();
                // Try again after a step rather than spin or stop.
                Some(SCHEDULER_STEP)
            }
        }
    }

    async fn look(&self) -> Result<Option<Duration>, ScheduleError> {
        let now = self.now();
        let enabled = self
            .ports
            .settings
            .app_settings()
            .await?
            .scheduled_tasks_enabled;
        let was = self.state().was_enabled.replace(enabled);
        let mut earliest: Option<DateTime<Utc>> = None;
        let mut changed = false;
        if enabled {
            // Startup, or the setting just turned on: due times are worked out again from now,
            // so a time-zone change takes effect. Runs due while the app was closed are still
            // found below, from their stored time; runs due while the setting was off are not.
            let turned_on = was == Some(false);
            for schedule in self.ports.store.list_schedules().await? {
                if !schedule.enabled {
                    continue;
                }
                let next = match schedule.next_due_at {
                    Some(due) if due <= now && !turned_on => {
                        changed = true;
                        self.came_due(&schedule, due, now).await?
                    }
                    Some(due) if was == Some(true) => due,
                    _ => {
                        let next = self.ports.clock.next_due(&schedule.cadence, now);
                        if schedule.next_due_at != Some(next) {
                            self.ports
                                .store
                                .set_next_due(schedule.id, Some(next))
                                .await?;
                            changed = true;
                        }
                        next
                    }
                };
                earliest = Some(earliest.map_or(next, |e| e.min(next)));
            }
            changed |= self.start_next().await?;
        } else {
            changed |= self
                .drop_pending("Scheduled tasks were turned off.")
                .await?;
        }
        // Deadlines are kept with the setting off too: a run already going still ends.
        let deadlines: Vec<(Uuid, DateTime<Utc>)> = self
            .state()
            .active
            .iter()
            .filter(|(_, run)| !run.timed_out)
            .map(|(chat, run)| (*chat, run.deadline))
            .collect();
        for (chat, deadline) in deadlines {
            if deadline <= now {
                if let Some(run) = self.state().active.get_mut(&chat) {
                    run.timed_out = true;
                }
                DiagnosticEvent::new("schedules", "run_timed_out")
                    .chat(chat)
                    .record();
                self.ports.queue.stop_chat(chat);
            } else {
                earliest = Some(earliest.map_or(deadline, |e| e.min(deadline)));
            }
        }
        if changed {
            self.changed();
        }
        Ok(sleep_step(earliest, now))
    }

    /// A schedule's due time has come: start, queue, skip or record it as missed, and store
    /// its next due time. Returns that time.
    async fn came_due(
        &self,
        schedule: &Schedule,
        due: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, ScheduleError> {
        let busy = self.state().busy(schedule.id);
        match due_action(due, now, busy) {
            DueAction::NotYet => return Ok(due),
            DueAction::Start => {
                self.state().pending.push_back(PendingRun {
                    schedule: schedule.id,
                    due_at: due,
                });
            }
            DueAction::Missed => {
                self.record(schedule.id, due, RunOutcome::Missed, None)
                    .await?
            }
            DueAction::Skip => {
                self.record(
                    schedule.id,
                    due,
                    RunOutcome::Skipped,
                    Some("The previous run was still going."),
                )
                .await?
            }
        }
        let next = self.ports.clock.next_due(&schedule.cadence, now.max(due));
        self.ports
            .store
            .set_next_due(schedule.id, Some(next))
            .await?;
        Ok(next)
    }

    /// Record a run that never started.
    async fn record(
        &self,
        schedule: Uuid,
        due_at: DateTime<Utc>,
        outcome: RunOutcome,
        detail: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let now = self.now();
        DiagnosticEvent::new("schedules", "run_recorded")
            .fact("schedule", schedule.to_string())
            .fact("outcome", outcome.key())
            .record();
        self.ports
            .store
            .insert_run(&ScheduleRun {
                id: Uuid::new_v4(),
                schedule_id: schedule,
                chat_id: None,
                due_at,
                started_at: None,
                finished_at: Some(now),
                outcome: Some(outcome),
                detail: detail.map(ToOwned::to_owned),
            })
            .await
    }

    async fn drop_pending(&self, reason: &str) -> Result<bool, PersistenceError> {
        let pending: Vec<PendingRun> = self.state().pending.drain(..).collect();
        for run in &pending {
            self.record(run.schedule, run.due_at, RunOutcome::Skipped, Some(reason))
                .await?;
        }
        Ok(!pending.is_empty())
    }

    /// Start waiting runs while no run holds the place. A run waiting for the user does not.
    async fn start_next(&self) -> Result<bool, ScheduleError> {
        let mut started = false;
        loop {
            let next = {
                let mut state = self.state();
                if state.active.values().any(|run| !run.waiting) {
                    return Ok(started);
                }
                state.pending.pop_front()
            };
            let Some(next) = next else {
                return Ok(started);
            };
            started = true;
            self.start_run(next).await?;
        }
    }

    async fn start_run(&self, pending: PendingRun) -> Result<(), ScheduleError> {
        let Some(schedule) = self.ports.store.find_schedule(pending.schedule).await? else {
            return Ok(());
        };
        let now = self.now();
        let mut run = ScheduleRun {
            id: Uuid::new_v4(),
            schedule_id: schedule.id,
            chat_id: None,
            due_at: pending.due_at,
            started_at: Some(now),
            finished_at: None,
            outcome: None,
            detail: None,
        };
        let preferences = ChatPreferences {
            project_id: schedule.project_id.clone(),
            execution: ExecutionSettings {
                plan_mode: false,
                ..schedule.execution.clone()
            },
            binding_workspace: None,
            new_session: false,
        };
        if let Err(reason) = self.check(&preferences).await? {
            run.finished_at = Some(now);
            run.outcome = Some(RunOutcome::Failed);
            run.detail = Some(reason);
            self.ports.store.insert_run(&run).await?;
            DiagnosticEvent::new("schedules", "run_failed_to_start")
                .fact("schedule", schedule.id.to_string())
                .record();
            return Ok(());
        }
        self.ports.store.insert_run(&run).await?;
        let chat_id = Uuid::new_v4();
        let title = {
            let base = format!("{} · {}", schedule.title, self.ports.clock.stamp(now));
            let mut state = self.state();
            let (title, count) = run_title(base.clone(), state.titles.get(&schedule.id));
            state.titles.insert(schedule.id, (base, count));
            title
        };
        let started = self
            .ports
            .chats
            .start_chat(StartChatInput {
                chat_id,
                preferences: preferences.clone(),
                draft: Draft {
                    text: schedule.prompt.clone(),
                    ..Default::default()
                },
                title: Some(title),
            })
            .await;
        let chat = match started {
            Ok(chat) => chat,
            Err(error) => {
                let detail = error.to_string();
                self.ports
                    .store
                    .finish_run(run.id, RunOutcome::Failed, now, Some(&detail))
                    .await?;
                return Ok(());
            }
        };
        self.ports.store.set_run_chat(run.id, chat_id).await?;
        self.state().active.insert(
            chat_id,
            ActiveRun {
                run: run.id,
                schedule: schedule.id,
                deadline: now + TimeDelta::minutes(i64::from(schedule.deadline_minutes.max(1))),
                waiting: false,
                timed_out: false,
            },
        );
        DiagnosticEvent::new("schedules", "run_started")
            .chat(chat_id)
            .fact("schedule", schedule.id.to_string())
            .fact("provider", preferences.execution.provider.label())
            .record();
        let _ = self
            .events
            .send(ScheduleEvent::RunStarted(Box::new(StartedRun {
                chat,
                preferences,
                schedule: ScheduledChat {
                    chat_id,
                    schedule_id: schedule.id,
                    schedule_title: schedule.title.clone(),
                },
            })));
        // As for a chat the user starts: deliver the first message now.
        self.ports.queue.resume(chat_id);
        Ok(())
    }

    /// Why a run cannot start, written for the user: its provider is off or its folder is gone.
    async fn check(
        &self,
        preferences: &ChatPreferences,
    ) -> Result<Result<(), String>, PersistenceError> {
        let provider = preferences.execution.provider;
        if !self
            .ports
            .settings
            .app_settings()
            .await?
            .provider(provider)
            .enabled
        {
            return Ok(Err(format!(
                "{} is turned off in Settings.",
                provider.label()
            )));
        }
        let projects = self.ports.workspace.list_projects().await?;
        Ok(
            effective_workspace(&self.ports.launch_folder, preferences, &projects)
                .map(|_| ())
                .map_err(|error| error.to_string()),
        )
    }

    /// A run's turn ended: record it, delete chats beyond the schedule's retention, and let
    /// the next waiting run start.
    async fn run_finished(
        &self,
        chat: Uuid,
        result: Result<(), String>,
        stopped: bool,
    ) -> Result<(), ScheduleError> {
        let Some(active) = self.state().active.remove(&chat) else {
            return Ok(());
        };
        let outcome = match (&result, stopped) {
            (Ok(()), _) => RunOutcome::Completed,
            (Err(_), true) if active.timed_out => RunOutcome::TimedOut,
            (Err(_), true) => RunOutcome::Stopped,
            (Err(_), false) => RunOutcome::Failed,
        };
        let detail = match (&result, outcome) {
            (Err(error), RunOutcome::Failed) => Some(error.as_str()),
            _ => None,
        };
        self.ports
            .store
            .finish_run(active.run, outcome, self.now(), detail)
            .await?;
        DiagnosticEvent::new("schedules", "run_finished")
            .chat(chat)
            .fact("outcome", outcome.key())
            .record();
        if let Err(error) = self.retain(active.schedule).await {
            DiagnosticEvent::new("schedules", "retention_failed")
                .detail(error_chain(&error))
                .record();
        }
        if self
            .ports
            .settings
            .app_settings()
            .await?
            .scheduled_tasks_enabled
        {
            self.start_next().await?;
        } else {
            self.drop_pending("Scheduled tasks were turned off.")
                .await?;
        }
        self.changed();
        Ok(())
    }

    /// Delete the schedule's run chats beyond its last `keep_runs`, except a chat the user
    /// wrote in or one with a turn still going.
    async fn retain(&self, schedule: Uuid) -> Result<(), ScheduleError> {
        let Some(schedule) = self.ports.store.find_schedule(schedule).await? else {
            return Ok(());
        };
        let chats: Vec<Uuid> = self
            .ports
            .store
            .runs_of(schedule.id)
            .await?
            .into_iter()
            .filter_map(|run| run.chat_id)
            .collect();
        let keep = usize::try_from(schedule.keep_runs.max(1)).unwrap_or(usize::MAX);
        for chat in chats.into_iter().skip(keep) {
            if self.state().active.contains_key(&chat)
                || self.ports.store.user_messages_in(chat).await? > 1
            {
                continue;
            }
            match self.ports.queue.delete_chat(chat).await {
                Ok(()) => {
                    DiagnosticEvent::new("schedules", "run_chat_deleted")
                        .chat(chat)
                        .record();
                    let _ = self.events.send(ScheduleEvent::ChatDeleted(chat));
                }
                Err(error) => DiagnosticEvent::new("schedules", "run_chat_delete_failed")
                    .chat(chat)
                    .detail(error_chain(&error))
                    .record(),
            }
        }
        Ok(())
    }

    fn run_waiting(&self, chat: Uuid, waiting: bool) -> bool {
        let mut state = self.state();
        match state.active.get_mut(&chat) {
            Some(run) if run.waiting != waiting => {
                run.waiting = waiting;
                true
            }
            _ => false,
        }
    }

    /// Every schedule, oldest first, with its last run.
    pub async fn summaries(&self) -> Result<Vec<ScheduleSummary>, ScheduleError> {
        let mut summaries = Vec::new();
        for schedule in self.ports.store.list_schedules().await? {
            let last_run = self
                .ports
                .store
                .runs_of(schedule.id)
                .await?
                .into_iter()
                .next();
            let busy = self.state().busy(schedule.id);
            summaries.push(ScheduleSummary {
                schedule,
                last_run,
                busy,
            });
        }
        Ok(summaries)
    }

    /// Create or update a schedule. Its next due time is worked out from now.
    pub async fn save(&self, schedule: Schedule) -> Result<Schedule, ScheduleError> {
        let mut schedule = checked(schedule)?;
        let _one = self.work.lock().await;
        schedule.next_due_at = schedule
            .enabled
            .then(|| self.ports.clock.next_due(&schedule.cadence, self.now()));
        self.ports.store.save_schedule(&schedule).await?;
        drop(_one);
        self.changed();
        self.wake();
        Ok(schedule)
    }

    pub async fn find(&self, id: Uuid) -> Result<Option<Schedule>, ScheduleError> {
        Ok(self.ports.store.find_schedule(id).await?)
    }

    /// When a schedule with `cadence` would next be due, from now.
    pub fn next_due(&self, cadence: &Cadence) -> DateTime<Utc> {
        self.ports.clock.next_due(cadence, self.now())
    }

    /// A short local date and time, as run titles show them.
    pub fn stamp(&self, at: DateTime<Utc>) -> String {
        self.ports.clock.stamp(at)
    }

    pub async fn set_enabled(&self, id: Uuid, enabled: bool) -> Result<(), ScheduleError> {
        let schedule = self
            .ports
            .store
            .find_schedule(id)
            .await?
            .ok_or_else(|| invalid("That schedule no longer exists."))?;
        self.save(Schedule {
            enabled,
            ..schedule
        })
        .await
        .map(|_| ())
    }

    /// Delete a schedule and its run history. Its chats stay; a run going now finishes.
    pub async fn delete(&self, id: Uuid) -> Result<(), ScheduleError> {
        let _one = self.work.lock().await;
        self.state().pending.retain(|run| run.schedule != id);
        self.ports.store.delete_schedule(id).await?;
        drop(_one);
        self.changed();
        self.wake();
        Ok(())
    }

    /// Start a run now, outside the cadence. Its next due time is unchanged.
    pub async fn run_now(&self, id: Uuid) -> Result<(), ScheduleError> {
        let _one = self.work.lock().await;
        if !self
            .ports
            .settings
            .app_settings()
            .await?
            .scheduled_tasks_enabled
        {
            return Err(invalid("Turn on scheduled tasks first."));
        }
        if self.ports.store.find_schedule(id).await?.is_none() {
            return Err(invalid("That schedule no longer exists."));
        }
        if self.state().busy(id) {
            return Err(invalid("A run of this schedule is still going."));
        }
        self.state().pending.push_back(PendingRun {
            schedule: id,
            due_at: self.now(),
        });
        self.start_next().await?;
        drop(_one);
        self.changed();
        self.wake();
        Ok(())
    }

    /// Every chat a schedule started that still exists.
    pub async fn scheduled_chats(&self) -> Result<Vec<ScheduledChat>, PersistenceError> {
        self.ports.store.scheduled_chats().await
    }

    /// The schedule that started `chat`, if one did.
    pub async fn scheduled_chat(
        &self,
        chat: Uuid,
    ) -> Result<Option<ScheduledChat>, PersistenceError> {
        self.ports.store.scheduled_chat(chat).await
    }
}

/// A schedule as it would be saved, or why it cannot be: a one-line title of at most 60
/// characters, a trimmed prompt, a valid cadence, and never Plan mode.
pub fn checked(mut schedule: Schedule) -> Result<Schedule, ScheduleError> {
    schedule.title = schedule
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(60)
        .collect();
    if schedule.title.is_empty() {
        return Err(invalid("Give the schedule a title."));
    }
    schedule.prompt = schedule.prompt.trim().to_owned();
    if schedule.prompt.is_empty() {
        return Err(invalid("Write the prompt each run starts with."));
    }
    schedule.cadence.validate().map_err(invalid)?;
    if schedule.keep_runs == 0 {
        return Err(invalid("Keep at least one run."));
    }
    if schedule.deadline_minutes == 0 {
        return Err(invalid("Give each run at least a minute."));
    }
    schedule.execution.plan_mode = false;
    Ok(schedule)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, h, m, s).unwrap()
    }

    #[test]
    fn a_due_run_starts_unless_it_is_late_or_its_schedule_is_busy() {
        let due = at(9, 0, 0);
        assert_eq!(due_action(due, at(8, 59, 59), false), DueAction::NotYet);
        assert_eq!(due_action(due, due, false), DueAction::Start);
        // A minute's step and a little sleep later is still on time.
        assert_eq!(due_action(due, at(9, 1, 30), false), DueAction::Start);
        assert_eq!(due_action(due, at(9, 2, 0), false), DueAction::Start);
        assert_eq!(due_action(due, at(9, 2, 1), false), DueAction::Missed);
        // After a night asleep, missed even though the schedule is busy.
        assert_eq!(due_action(due, at(17, 0, 0), true), DueAction::Missed);
        assert_eq!(due_action(due, at(9, 0, 30), true), DueAction::Skip);
    }

    #[test]
    fn a_second_run_in_the_same_minute_gets_a_number() {
        let base = "Eval summary · Dec 9, 19:14".to_owned();
        let first = run_title(base.clone(), None);
        assert_eq!(first, (base.clone(), 1));
        let second = run_title(base.clone(), Some(&(base.clone(), first.1)));
        assert_eq!(second, ("Eval summary · Dec 9, 19:14 (2)".to_owned(), 2));
        let third = run_title(base.clone(), Some(&(base.clone(), second.1)));
        assert_eq!(third.0, "Eval summary · Dec 9, 19:14 (3)");
        // The next minute is the short title again.
        let later = "Eval summary · Dec 9, 19:15".to_owned();
        assert_eq!(run_title(later.clone(), Some(&(base, 3))), (later, 1));
    }

    #[test]
    fn the_scheduler_sleeps_in_steps_of_at_most_a_minute_and_not_at_all_when_idle() {
        let now = at(9, 0, 0);
        assert_eq!(sleep_step(None, now), None);
        assert_eq!(
            sleep_step(Some(at(9, 0, 20)), now),
            Some(Duration::from_secs(20))
        );
        assert_eq!(sleep_step(Some(at(15, 0, 0)), now), Some(SCHEDULER_STEP));
        assert_eq!(sleep_step(Some(at(8, 0, 0)), now), Some(Duration::ZERO));
    }
}
