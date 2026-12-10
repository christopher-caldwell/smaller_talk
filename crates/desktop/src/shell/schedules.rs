//! The Scheduled Tasks settings tab, and the "Started by schedule" line in a run's chat.
//! The form's text fields exist only while the form is open.
use super::settings::{caption, control, separator, setting_row, surface, toggle};
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CadenceKind {
    EveryHours,
    Daily,
    Weekdays,
    Weekly,
}

impl CadenceKind {
    const ALL: [Self; 4] = [Self::EveryHours, Self::Daily, Self::Weekdays, Self::Weekly];
    fn of(cadence: &Cadence) -> Self {
        match cadence {
            Cadence::EveryHours { .. } => Self::EveryHours,
            Cadence::Daily { .. } => Self::Daily,
            Cadence::Weekdays { .. } => Self::Weekdays,
            Cadence::Weekly { .. } => Self::Weekly,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::EveryHours => "Every N hours",
            Self::Daily => "Daily",
            Self::Weekdays => "Weekdays",
            Self::Weekly => "Weekly",
        }
    }
}

/// A form field chosen from a dropdown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScheduleField {
    Repeat,
    Day,
    Folder,
    Model,
    Effort,
    Permissions,
}

impl ScheduleField {
    pub(crate) fn anchor(self) -> &'static str {
        match self {
            Self::Repeat => "schedule-repeat",
            Self::Day => "schedule-day",
            Self::Folder => "schedule-folder",
            Self::Model => "schedule-model",
            Self::Effort => "schedule-effort",
            Self::Permissions => "schedule-permissions",
        }
    }
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Repeat => "Repeat",
            Self::Day => "Day",
            Self::Folder => "Folder",
            Self::Model => "Model",
            Self::Effort => "Effort",
            Self::Permissions => "Permissions for each run",
        }
    }
}

/// A value chosen in one of the form's dropdowns.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ScheduleChoice {
    Repeat(CadenceKind),
    Day(u8),
    Folder(Option<String>),
    Model(Provider, String),
    Effort(Option<String>),
    Permissions(PermissionMode),
}

/// An hour and minute written as HH:MM.
fn parse_time(time: &str) -> Option<(u8, u8)> {
    let (hour, minute) = time.trim().split_once(':')?;
    Some((hour.trim().parse().ok()?, minute.trim().parse().ok()?))
}

/// A minute past the hour, written as `14` or `:14`.
fn parse_minute(minute: &str) -> Option<u8> {
    minute.trim().trim_start_matches(':').trim().parse().ok()
}

/// Read the form's cadence fields into a cadence. Errors are written for the user.
pub(crate) fn parse_cadence(
    kind: CadenceKind,
    weekday: u8,
    time: &str,
    minute: &str,
    hours: &str,
) -> Result<Cadence, String> {
    let cadence = if kind == CadenceKind::EveryHours {
        let hours = hours
            .trim()
            .parse::<u8>()
            .map_err(|_| "Enter the number of hours between runs, 1 to 24.".to_owned())?;
        let minute = parse_minute(minute)
            .filter(|m| *m < 60)
            .ok_or_else(|| "Enter the minute past the hour, 0 to 59.".to_owned())?;
        Cadence::EveryHours { hours, minute }
    } else {
        let (hour, minute) =
            parse_time(time).ok_or_else(|| "Enter the time as HH:MM, such as 09:00.".to_owned())?;
        match kind {
            CadenceKind::Daily => Cadence::Daily { hour, minute },
            CadenceKind::Weekdays => Cadence::Weekdays { hour, minute },
            _ => Cadence::Weekly {
                weekday,
                hour,
                minute,
            },
        }
    };
    cadence.validate().map_err(ToOwned::to_owned)?;
    Ok(cadence)
}

/// The time and minute fields after Repeat changes between "Every N hours" and a kind with a
/// clock time, so the field now shown keeps the minute the user chose: 19:14 becomes minute 14,
/// and minute 14 becomes 19:14, or 09:14 when the time field holds no time. A field that does
/// not parse is left as it is.
pub(crate) fn carry_minute(
    from: CadenceKind,
    to: CadenceKind,
    time: &str,
    minute: &str,
) -> (String, String) {
    let (time, minute) = (time.to_owned(), minute.to_owned());
    let hourly = |kind| kind == CadenceKind::EveryHours;
    if hourly(from) == hourly(to) {
        return (time, minute);
    }
    if hourly(to) {
        match parse_time(&time) {
            Some((_, m)) => (time, format!("{m:02}")),
            None => (time, minute),
        }
    } else {
        match parse_minute(&minute) {
            Some(m) => {
                let hour = parse_time(&time).map_or(9, |(h, _)| h);
                (format!("{hour:02}:{m:02}"), minute)
            }
            None => (time, minute),
        }
    }
}

/// The form's text fields, as typed.
pub(crate) struct FormText {
    pub title: String,
    pub prompt: String,
    pub time: String,
    pub minute: String,
    pub hours: String,
    pub keep: String,
    pub deadline: String,
}

/// What the form's fields hold once they are read.
#[derive(Debug, PartialEq)]
pub(crate) struct FormValues {
    pub cadence: Cadence,
    pub keep_runs: u32,
    pub deadline_minutes: u32,
}

/// Check every field the form shows, in the order it shows them. The message is shown in the
/// form, written for the user.
pub(crate) fn read_form(
    kind: CadenceKind,
    weekday: u8,
    text: &FormText,
) -> Result<FormValues, String> {
    if text.title.trim().is_empty() {
        return Err("Give the schedule a title.".into());
    }
    if text.prompt.trim().is_empty() {
        return Err("Write the prompt each run starts with.".into());
    }
    let cadence = parse_cadence(kind, weekday, &text.time, &text.minute, &text.hours)?;
    let keep_runs = text
        .keep
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=1000).contains(n))
        .ok_or("Keep between 1 and 1000 runs.")?;
    let deadline_minutes = text
        .deadline
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=24 * 60).contains(n))
        .ok_or("Give each run between 1 and 1440 minutes.")?;
    Ok(FormValues {
        cadence,
        keep_runs,
        deadline_minutes,
    })
}

pub(crate) struct ScheduleEditors {
    title: Entity<Composer>,
    prompt: Entity<Composer>,
    time: Entity<Composer>,
    minute: Entity<Composer>,
    hours: Entity<Composer>,
    keep: Entity<Composer>,
    deadline: Entity<Composer>,
}

pub(crate) struct ScheduleForm {
    /// The schedule's id, chosen when the form opens so saving twice cannot make two.
    id: Uuid,
    /// The schedule being edited, or `None` for a new one.
    editing: Option<Schedule>,
    /// Why the fields cannot be saved, shown above the Save button.
    pub error: Option<String>,
    kind: CadenceKind,
    weekday: u8,
    project: Option<String>,
    execution: ExecutionSettings,
    editors: ScheduleEditors,
}

#[derive(Default)]
pub(crate) struct ScheduleUi {
    pub summaries: Vec<ScheduleSummary>,
    pub form: Option<ScheduleForm>,
    /// Each chat a schedule started, by chat.
    pub chats: HashMap<Uuid, ScheduledChat>,
    /// Why a schedule's last Run now, switch or Delete was refused, shown under its row,
    /// and whether a run of it was going then.
    pub notices: HashMap<Uuid, (String, bool)>,
}

impl ScheduleUi {
    /// An action on a schedule's row was refused: say why under that row.
    pub(crate) fn action_failed(&mut self, id: Uuid, error: String) {
        let busy = self
            .summaries
            .iter()
            .any(|summary| summary.schedule.id == id && summary.busy);
        self.notices.insert(id, (error, busy));
    }

    /// The schedules were read again. A notice goes with its schedule, and one given while a
    /// run was going goes once that run is over.
    pub(crate) fn loaded(&mut self, summaries: Vec<ScheduleSummary>) {
        self.notices.retain(|id, (_, while_busy)| {
            summaries
                .iter()
                .find(|summary| summary.schedule.id == *id)
                .is_some_and(|summary| summary.busy || !*while_busy)
        });
        self.summaries = summaries;
    }
}

enum ScheduleAction {
    Save(Schedule),
    Enable(Uuid, bool),
    Delete(Uuid),
    RunNow(Uuid),
}

impl ChatsView {
    /// Read the schedules again, for the settings tab.
    pub(crate) fn load_schedules(&self) {
        let scheduler = self.services.scheduler.clone();
        let notices = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = scheduler.summaries().await.map_err(|e| e.to_string());
            let _ = notices.send(UiEvent::Schedules(result));
        });
    }

    fn schedule_action(&mut self, action: ScheduleAction) {
        if let ScheduleAction::Enable(id, _)
        | ScheduleAction::Delete(id)
        | ScheduleAction::RunNow(id) = &action
        {
            self.schedule_ui.notices.remove(id);
        }
        let scheduler = self.services.scheduler.clone();
        let notices = self.sender.clone();
        let target = match &action {
            ScheduleAction::Save(_) => None,
            ScheduleAction::Enable(id, _)
            | ScheduleAction::Delete(id)
            | ScheduleAction::RunNow(id) => Some(*id),
        };
        self.services.runtime.spawn(async move {
            let result = match action {
                ScheduleAction::Save(schedule) => {
                    let id = schedule.id;
                    let saved = scheduler.save(schedule).await.map(|_| ());
                    let _ = notices.send(UiEvent::ScheduleSaved(
                        id,
                        saved.map_err(|error| error.to_string()),
                    ));
                    Ok(())
                }
                ScheduleAction::Enable(id, enabled) => scheduler.set_enabled(id, enabled).await,
                ScheduleAction::Delete(id) => scheduler.delete(id).await,
                ScheduleAction::RunNow(id) => scheduler.run_now(id).await,
            };
            if let (Err(error), Some(id)) = (result, target) {
                let _ = notices.send(UiEvent::ScheduleFailed(id, error.to_string()));
            }
            let result = scheduler.summaries().await.map_err(|e| e.to_string());
            let _ = notices.send(UiEvent::Schedules(result));
        });
    }

    fn open_schedule_form(
        &mut self,
        editing: Option<Schedule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let defaults = self.new_chat_settings().unwrap_or_default();
        let base = editing.clone().unwrap_or_else(|| Schedule {
            id: Uuid::new_v4(),
            title: String::new(),
            prompt: String::new(),
            project_id: None,
            execution: ExecutionSettings {
                plan_mode: false,
                ..defaults
            },
            cadence: Cadence::default(),
            enabled: true,
            next_due_at: None,
            keep_runs: DEFAULT_KEEP_RUNS,
            deadline_minutes: DEFAULT_DEADLINE_MINUTES,
            created_at: chrono::Utc::now(),
        });
        let field = |cx: &mut Context<Self>, text: String, placeholder: &str, multi: bool| {
            let editor = cx.new(if multi {
                Composer::new_editor
            } else {
                Composer::new_single_line
            });
            editor.update(cx, |e, _| {
                e.set_font_size(13.);
                e.set_placeholder(placeholder);
            });
            (editor, text)
        };
        let (hour, minute) = base.cadence.time();
        let hour = if CadenceKind::of(&base.cadence) == CadenceKind::EveryHours {
            9
        } else {
            hour
        };
        let time = format!("{hour:02}:{minute:02}");
        let minute = format!("{minute:02}");
        let hours = match base.cadence {
            Cadence::EveryHours { hours, .. } => hours.to_string(),
            _ => "4".into(),
        };
        let fields = [
            field(cx, base.title.clone(), "Morning summary", false),
            field(
                cx,
                base.prompt.clone(),
                "What the agent should do each run",
                true,
            ),
            field(cx, time, "09:00", false),
            field(cx, minute, "00", false),
            field(cx, hours, "4", false),
            field(cx, base.keep_runs.to_string(), "10", false),
            field(cx, base.deadline_minutes.to_string(), "30", false),
        ];
        for (editor, text) in &fields {
            editor.update(cx, |e, cx| e.set_content(text.clone(), window, cx));
        }
        let [title, prompt, time, minute, hours, keep, deadline] = fields.map(|(editor, _)| editor);
        title.focus_handle(cx).focus(window, cx);
        self.schedule_ui.form = Some(ScheduleForm {
            id: base.id,
            error: None,
            kind: CadenceKind::of(&base.cadence),
            weekday: match base.cadence {
                Cadence::Weekly { weekday, .. } => weekday,
                _ => 0,
            },
            project: base.project_id.clone(),
            execution: base.execution.clone(),
            editing,
            editors: ScheduleEditors {
                title,
                prompt,
                time,
                minute,
                hours,
                keep,
                deadline,
            },
        });
        cx.notify();
    }

    fn submit_schedule_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.schedule_ui.form else {
            return;
        };
        let text = |editor: &Entity<Composer>| editor.read(cx).content();
        let e = &form.editors;
        let fields = FormText {
            title: text(&e.title),
            prompt: text(&e.prompt),
            time: text(&e.time),
            minute: text(&e.minute),
            hours: text(&e.hours),
            keep: text(&e.keep),
            deadline: text(&e.deadline),
        };
        let read = read_form(form.kind, form.weekday, &fields);
        let values = match read {
            Ok(values) => values,
            Err(error) => {
                if let Some(form) = &mut self.schedule_ui.form {
                    form.error = Some(error);
                }
                cx.notify();
                return;
            }
        };
        let base = form.editing.clone();
        let schedule = Schedule {
            id: form.id,
            title: fields.title,
            prompt: fields.prompt,
            project_id: form.project.clone(),
            execution: form.execution.clone(),
            cadence: values.cadence,
            enabled: base.as_ref().is_none_or(|s| s.enabled),
            next_due_at: None,
            keep_runs: values.keep_runs,
            deadline_minutes: values.deadline_minutes,
            created_at: base.map_or_else(chrono::Utc::now, |s| s.created_at),
        };
        if let Some(form) = &mut self.schedule_ui.form {
            form.error = None;
        }
        // The form stays open until the save is done, so a refusal is shown in it.
        self.schedule_action(ScheduleAction::Save(schedule));
        cx.notify();
    }

    /// A save finished: close its form, or show why it was refused in the form.
    pub(crate) fn schedule_saved(&mut self, id: Uuid, result: Result<(), String>) {
        let form = self.schedule_ui.form.as_mut().filter(|form| form.id == id);
        match (result, form) {
            (Ok(()), Some(_)) => self.schedule_ui.form = None,
            (Ok(()), None) => {}
            (Err(error), Some(form)) => form.error = Some(error),
            (Err(error), None) => self.banner = Some(error),
        }
    }

    /// The models a schedule can use: every visible model of an enabled provider.
    fn schedule_models(&self) -> Vec<(Provider, String)> {
        PROVIDERS
            .into_iter()
            .filter(|p| self.app_settings.provider(*p).enabled)
            .flat_map(|provider| {
                self.catalogs
                    .get(&provider)
                    .and_then(|r| r.as_ref().ok())
                    .into_iter()
                    .flat_map(move |c| c.models.iter().map(move |m| (provider, m.id.clone())))
            })
            .filter(|(p, m)| self.app_settings.visible(*p, m))
            .collect()
    }

    fn schedule_model(&self, provider: Provider, model: Option<&str>) -> Option<&ModelCapability> {
        self.catalogs
            .get(&provider)?
            .as_ref()
            .ok()?
            .models
            .iter()
            .find(|m| Some(m.id.as_str()) == model)
    }

    fn project_label(&self, project: Option<&str>) -> String {
        match project {
            None => "Launch folder".into(),
            Some(id) => self
                .projects
                .iter()
                .find(|p| p.id.to_string() == id)
                .map_or_else(|| "Missing project".into(), |p| p.name.clone()),
        }
    }

    /// The dropdown choices for one of the form's fields.
    pub(super) fn schedule_choices(&self, field: ScheduleField) -> Vec<PickerChoice> {
        let Some(form) = &self.schedule_ui.form else {
            return Vec::new();
        };
        let choice = |label: String, selected: bool, choice: ScheduleChoice| PickerChoice {
            label,
            selected,
            action: PickerAction::Schedule(choice),
        };
        let execution = &form.execution;
        match field {
            ScheduleField::Repeat => CadenceKind::ALL
                .into_iter()
                .map(|kind| {
                    choice(
                        kind.label().into(),
                        kind == form.kind,
                        ScheduleChoice::Repeat(kind),
                    )
                })
                .collect(),
            ScheduleField::Day => (0..7u8)
                .map(|day| {
                    choice(
                        WEEKDAY_NAMES[usize::from(day)].into(),
                        day == form.weekday,
                        ScheduleChoice::Day(day),
                    )
                })
                .collect(),
            ScheduleField::Folder => std::iter::once(None)
                .chain(self.projects.iter().map(|p| Some(p.id.to_string())))
                .map(|project| {
                    choice(
                        self.project_label(project.as_deref()),
                        project == form.project,
                        ScheduleChoice::Folder(project),
                    )
                })
                .collect(),
            ScheduleField::Model => self
                .schedule_models()
                .into_iter()
                .map(|(provider, model)| {
                    let label = self
                        .schedule_model(provider, Some(&model))
                        .map_or_else(|| model.clone(), |m| m.label.clone());
                    choice(
                        format!("{} · {label}", provider.label()),
                        execution.provider == provider
                            && execution.model.as_deref() == Some(model.as_str()),
                        ScheduleChoice::Model(provider, model),
                    )
                })
                .collect(),
            ScheduleField::Effort => {
                let efforts = self
                    .schedule_model(execution.provider, execution.model.as_deref())
                    .map(|m| m.efforts.clone())
                    .unwrap_or_default();
                std::iter::once(None)
                    .chain(efforts.into_iter().map(Some))
                    .map(|effort| {
                        choice(
                            effort
                                .as_deref()
                                .map_or_else(|| "Provider default".into(), effort_label),
                            effort == execution.effort,
                            ScheduleChoice::Effort(effort),
                        )
                    })
                    .collect()
            }
            ScheduleField::Permissions => PermissionMode::ALL
                .into_iter()
                .map(|mode| {
                    choice(
                        mode.label().into(),
                        mode == execution.permission_mode(),
                        ScheduleChoice::Permissions(mode),
                    )
                })
                .collect(),
        }
    }

    /// A choice made in one of the form's dropdowns.
    pub(super) fn choose_schedule(
        &mut self,
        choice: ScheduleChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let ScheduleChoice::Repeat(kind) = choice {
            self.set_kind(kind, window, cx);
            return;
        }
        let effort_of = |this: &Self, provider, model: &str| {
            this.schedule_model(provider, Some(model))
                .and_then(|m| m.default_effort.clone())
        };
        let default_effort = match &choice {
            ScheduleChoice::Model(provider, model) => effort_of(self, *provider, model),
            _ => None,
        };
        let Some(form) = &mut self.schedule_ui.form else {
            return;
        };
        match choice {
            ScheduleChoice::Repeat(_) => {}
            ScheduleChoice::Day(day) => form.weekday = day,
            ScheduleChoice::Folder(project) => form.project = project,
            ScheduleChoice::Model(provider, model) => {
                let mode = form.execution.permission_mode();
                form.execution = ExecutionSettings {
                    provider,
                    model: Some(model),
                    effort: default_effort,
                    plan_mode: false,
                    permissions: [(provider, mode)].into(),
                };
            }
            ScheduleChoice::Effort(effort) => form.execution.effort = effort,
            ScheduleChoice::Permissions(mode) => {
                form.execution.permissions = [(form.execution.provider, mode)].into();
            }
        }
        cx.notify();
    }

    /// A new Repeat choice. The time or minute field it shows keeps the minute chosen.
    fn set_kind(&mut self, kind: CadenceKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.schedule_ui.form else {
            return;
        };
        let from = form.kind;
        form.kind = kind;
        let (time_editor, minute_editor) = (form.editors.time.clone(), form.editors.minute.clone());
        let (time, minute) = carry_minute(
            from,
            kind,
            &time_editor.read(cx).content(),
            &minute_editor.read(cx).content(),
        );
        time_editor.update(cx, |e, cx| {
            if e.content() != time {
                e.set_content(time, window, cx);
            }
        });
        minute_editor.update(cx, |e, cx| {
            if e.content() != minute {
                e.set_content(minute, window, cx);
            }
        });
        cx.notify();
    }

    /// A bordered button with a chevron that opens a field's list of choices.
    fn schedule_dropdown(
        &self,
        field: ScheduleField,
        label: String,
        width: gpui::Pixels,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let open = self.popup.is_some_and(
            |p| matches!(p, Popup::Settings(settings::SettingsPicker::Schedule(f)) if f == field),
        );
        let button = control(field.anchor(), cx, move |this, window, cx| {
            this.open_picker(
                Popup::Settings(settings::SettingsPicker::Schedule(field)),
                window,
                cx,
            )
        })
        .w(width)
        .h(px(28.))
        .px_2()
        .bg(rgb(COMPOSER))
        .border_color(rgb(if open { FOCUS } else { BORDER }))
        .flex()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w(px(0.)).truncate().child(label))
        .child(icon("chevron-down").size(px(11.)).text_color(rgb(MUTED)));
        self.picker_control(None, field.anchor(), button, cx)
            .flex_shrink_0()
    }

    fn render_schedule_form(&self, window: &Window, cx: &Context<Self>) -> Option<gpui::Div> {
        let form = self.schedule_ui.form.as_ref()?;
        // A text box with a thin border that brightens while it has focus.
        let input = |editor: &Entity<Composer>| {
            div()
                .px_2()
                .py_1()
                .min_h(px(28.))
                .rounded_md()
                .border_1()
                .border_color(rgb(if editor.focus_handle(cx).is_focused(window) {
                    FOCUS
                } else {
                    BORDER
                }))
                .bg(rgb(COMPOSER))
                .text_size(px(13.))
                .child(editor.clone())
        };
        let narrow =
            |editor: &Entity<Composer>, width: f32| input(editor).w(px(width)).flex_shrink_0();
        let label = |text: &'static str| {
            div()
                .w(px(130.))
                .flex_shrink_0()
                .text_size(px(13.))
                .child(text)
        };
        let inline = |text: &'static str| {
            div()
                .flex_shrink_0()
                .text_size(px(13.))
                .text_color(rgb(MUTED))
                .child(text)
        };
        let line = |name: &'static str| row().w_full().gap_2().child(label(name));
        let heading = |text: &'static str| {
            div()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(text)
        };
        let group = |title: &'static str| {
            div()
                .px_3()
                .py_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(heading(title))
        };
        let e = &form.editors;
        let execution = &form.execution;
        let model = self.schedule_model(execution.provider, execution.model.as_deref());
        let model_label = format!(
            "{} · {}",
            execution.provider.label(),
            model.map_or_else(
                || execution.model.clone().unwrap_or("Provider default".into()),
                |m| m.label.clone()
            )
        );
        let effort_text = execution
            .effort
            .as_deref()
            .map_or_else(|| "Provider default".into(), effort_label);
        let mode = execution.permission_mode();

        let what = group("What to run")
            .child(line("Title").child(input(&e.title).flex_1().min_w(px(0.))))
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .child(label("Prompt").pt_1())
                    .child(input(&e.prompt).flex_1().min_w(px(0.)).min_h(px(84.))),
            );

        let mut when = line("Repeat").flex_wrap().child(self.schedule_dropdown(
            ScheduleField::Repeat,
            form.kind.label().into(),
            px(150.),
            cx,
        ));
        if form.kind == CadenceKind::EveryHours {
            when = when
                .child(inline("Hours between"))
                .child(narrow(&e.hours, 48.))
                .child(inline("Minute past"))
                .child(narrow(&e.minute, 48.));
        } else {
            if form.kind == CadenceKind::Weekly {
                when = when.child(inline("on")).child(self.schedule_dropdown(
                    ScheduleField::Day,
                    WEEKDAY_NAMES[usize::from(form.weekday.min(6))].into(),
                    px(120.),
                    cx,
                ));
            }
            when = when
                .child(inline("at"))
                .child(narrow(&e.time, 64.))
                .child(inline("local time"));
        }
        let when = group("When").child(when);

        let mut how = group("How")
            .child(line("Folder").child(self.schedule_dropdown(
                ScheduleField::Folder,
                self.project_label(form.project.as_deref()),
                px(260.),
                cx,
            )))
            .child(line("Model").child(self.schedule_dropdown(
                ScheduleField::Model,
                model_label,
                px(260.),
                cx,
            )));
        if model.is_some_and(|m| !m.efforts.is_empty()) {
            how = how.child(line("Effort").child(self.schedule_dropdown(
                ScheduleField::Effort,
                effort_text,
                px(180.),
                cx,
            )));
        }
        how = how
            .child(line("Permissions").child(self.schedule_dropdown(
                ScheduleField::Permissions,
                mode.label().into(),
                px(180.),
                cx,
            )))
            .when(
                matches!(
                    mode,
                    PermissionMode::ProviderDefault
                        | PermissionMode::Supervised
                        | PermissionMode::AcceptEdits
                ),
                |s| {
                    s.child(div().pl(px(138.)).child(caption(
                        "With this mode a run can stop to ask for an approval. Nobody sees \
                         it until you open the chat, and the run is stopped at its deadline.",
                    )))
                },
            )
            .child(line("Keep last runs").child(narrow(&e.keep, 64.)))
            .child(line("Deadline (minutes)").child(narrow(&e.deadline, 64.)));

        let fields = surface()
            .child(what)
            .child(separator())
            .child(when)
            .child(separator())
            .child(how);
        let error = form.error.clone().map(|error| {
            div()
                .w_full()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(rgb(DANGER))
                .debug_selector(|| "schedule-form-error".into())
                .child(error)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(fields)
                .children(error)
                .child(
                    row()
                        .justify_end()
                        .child(
                            control("schedule-cancel", cx, |this, _, cx| {
                                this.schedule_ui.form = None;
                                cx.notify();
                            })
                            .px_2()
                            .py_1()
                            .text_color(rgb(MUTED))
                            .child("Cancel"),
                        )
                        .child(
                            control("schedule-save", cx, |this, _, cx| {
                                this.submit_schedule_form(cx)
                            })
                            .px_3()
                            .py_1()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(TEXT))
                            .child("Save schedule"),
                        ),
                ),
        )
    }

    fn render_schedule_row(&self, summary: &ScheduleSummary, cx: &Context<Self>) -> gpui::Div {
        let schedule = &summary.schedule;
        let id = schedule.id;
        let enabled = schedule.enabled;
        let local = |at: chrono::DateTime<chrono::Utc>| {
            at.with_timezone(&chrono::Local)
                .format("%b %-d, %H:%M")
                .to_string()
        };
        let mut facts = vec![
            schedule.cadence.label(),
            schedule.execution.provider.label().to_owned(),
            self.project_label(schedule.project_id.as_deref()),
        ];
        if summary.busy {
            facts.push("Running".into());
        } else if let Some(next) = schedule.next_due_at.filter(|_| enabled) {
            facts.push(format!("Next {}", local(next)));
        }
        let last = summary.last_run.as_ref().and_then(|run| {
            let outcome = run.outcome?;
            let when = run.finished_at.or(run.started_at).unwrap_or(run.due_at);
            let mut text = format!("Last run: {} {}", outcome.label(), local(when));
            if let Some(detail) = &run.detail {
                text.push_str(" · ");
                text.push_str(detail);
            }
            Some((text, outcome == RunOutcome::Failed))
        });
        let notice = self
            .schedule_ui
            .notices
            .get(&id)
            .map(|(text, _)| text.clone());
        let button = |name: &'static str, label: &'static str| {
            control(
                element_id(name, id),
                cx,
                move |this, window, cx| match name {
                    "schedule-run-now" => this.schedule_action(ScheduleAction::RunNow(id)),
                    "schedule-delete" => {
                        this.schedule_action(ScheduleAction::Delete(id));
                    }
                    _ => {
                        let schedule = this
                            .schedule_ui
                            .summaries
                            .iter()
                            .find(|s| s.schedule.id == id)
                            .map(|s| s.schedule.clone());
                        if let Some(schedule) = schedule {
                            this.open_schedule_form(Some(schedule), window, cx);
                        }
                    }
                },
            )
            .px_2()
            .py_1()
            .text_color(rgb(MUTED))
            .child(label)
        };
        setting_row()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(13.))
                            .truncate()
                            .child(schedule.title.clone()),
                    )
                    .child(caption(facts.join(" · ")))
                    .when_some(last, |s, (text, failed)| {
                        s.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(if failed { DANGER } else { MUTED }))
                                .child(text),
                        )
                    })
                    .when_some(notice, |s, text| {
                        s.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(DANGER))
                                .debug_selector(|| "schedule-row-notice".into())
                                .child(text),
                        )
                    }),
            )
            .child(button("schedule-run-now", "Run now"))
            .child(button("schedule-edit", "Edit"))
            .child(button("schedule-delete", "Delete"))
            .child(toggle(
                element_id("schedule-enabled", id),
                enabled,
                "Turn this schedule on or off".into(),
                cx,
                move |this, _, _| this.schedule_action(ScheduleAction::Enable(id, !enabled)),
            ))
    }

    pub(super) fn render_scheduled_tasks_page(
        &self,
        settings: &AppSettings,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let setting = setting_row()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(13.)).child("Run scheduled tasks"))
                    .child(caption(
                        "Run a saved prompt as a new chat at set times, while Smaller Talk \
                         is open. Agents in your chats can also list and manage schedules; \
                         every change they make asks you first.",
                    )),
            )
            .child(toggle(
                "scheduled-tasks-enabled",
                settings.scheduled_tasks_enabled,
                "Run scheduled tasks".into(),
                cx,
                |this, _, cx| {
                    let mut next = this.settings_for_edit();
                    next.scheduled_tasks_enabled = !next.scheduled_tasks_enabled;
                    this.save_global(next, cx);
                },
            ));
        let mut page = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(surface().child(setting))
            .child(caption(
                "Off by default. Each run is a model turn nobody watches, with the \
                 permissions you choose for it. A prompt that reads web pages or mail can be \
                 steered by what it reads. Runs due while the app is closed or the Mac is \
                 asleep are recorded as missed, not caught up. A run's chat cannot start \
                 linked chats or change schedules.",
            ));
        if !settings.scheduled_tasks_enabled {
            return page;
        }
        page = page.child(
            row()
                .pt_2()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Schedules"),
                )
                .when(self.schedule_ui.form.is_none(), |r| {
                    r.child(
                        control("schedule-new", cx, |this, window, cx| {
                            this.open_schedule_form(None, window, cx)
                        })
                        .px_2()
                        .py_1()
                        .text_color(rgb(ACCENT))
                        .child("New schedule"),
                    )
                }),
        );
        if let Some(form) = self.render_schedule_form(window, cx) {
            page = page.child(form);
        }
        if self.schedule_ui.summaries.is_empty() {
            page = page.child(caption("No schedules yet."));
        } else {
            let mut list = surface();
            for (index, summary) in self.schedule_ui.summaries.iter().enumerate() {
                if index > 0 {
                    list = list.child(separator());
                }
                list = list.child(self.render_schedule_row(summary, cx));
            }
            page = page.child(list);
        }
        page
    }

    /// "Started by schedule <title>" at the top of a run's chat.
    pub(crate) fn render_started_by_schedule(&self, id: Uuid) -> Option<gpui::AnyElement> {
        let scheduled = self.schedule_ui.chats.get(&id)?;
        Some(
            div()
                .flex_shrink_0()
                .w_full()
                .px(self.content_inset)
                .pt_2()
                .flex()
                .justify_center()
                .child(
                    row()
                        .w_full()
                        .max_w(px(800.))
                        .gap_1()
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .debug_selector(|| "started-by-schedule".into())
                        .child(icon("clock").size(px(12.)).text_color(rgb(MUTED)))
                        .child("Started by schedule")
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_color(rgb(TEXT))
                                .child(scheduled.schedule_title.clone()),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_reads_each_cadence() {
        assert_eq!(
            parse_cadence(CadenceKind::Daily, 0, "09:30", "x", ""),
            Ok(Cadence::Daily {
                hour: 9,
                minute: 30
            })
        );
        assert_eq!(
            parse_cadence(CadenceKind::Weekly, 4, " 18:05 ", "x", "x"),
            Ok(Cadence::Weekly {
                weekday: 4,
                hour: 18,
                minute: 5
            })
        );
        assert_eq!(
            parse_cadence(CadenceKind::EveryHours, 0, "19:14", ":15", "3"),
            Ok(Cadence::EveryHours {
                hours: 3,
                minute: 15
            })
        );
        assert_eq!(
            parse_cadence(CadenceKind::EveryHours, 0, "", "7", "1"),
            Ok(Cadence::EveryHours {
                hours: 1,
                minute: 7
            })
        );
        assert!(parse_cadence(CadenceKind::Daily, 0, "9", "", "").is_err());
        assert!(parse_cadence(CadenceKind::Weekdays, 0, "24:00", "", "").is_err());
        assert!(parse_cadence(CadenceKind::EveryHours, 0, "", "0", "25").is_err());
        assert!(parse_cadence(CadenceKind::EveryHours, 0, "", "60", "2").is_err());
        // The clock time is not read as the minute.
        assert!(parse_cadence(CadenceKind::EveryHours, 0, "", "19:14", "2").is_err());
    }

    #[test]
    fn changing_repeat_keeps_the_minute_valid_both_ways() {
        let (daily, hourly) = (CadenceKind::Daily, CadenceKind::EveryHours);
        // Daily 19:14 to every N hours: minute 14.
        let (time, minute) = carry_minute(daily, hourly, "19:14", "00");
        assert_eq!((time.as_str(), minute.as_str()), ("19:14", "14"));
        assert!(parse_cadence(hourly, 0, &time, &minute, "4").is_ok());
        // And back: the hour is kept and the minute follows the minute field.
        let (time, minute) = carry_minute(hourly, daily, &time, "30");
        assert_eq!((time.as_str(), minute.as_str()), ("19:30", "30"));
        assert!(parse_cadence(daily, 0, &time, &minute, "").is_ok());
        // With no time to keep the hour from, 09.
        assert_eq!(
            carry_minute(hourly, CadenceKind::Weekly, "", "14").0,
            "09:14"
        );
        // Between kinds with a clock time nothing changes.
        assert_eq!(
            carry_minute(daily, CadenceKind::Weekdays, "7:5", "x"),
            ("7:5".to_owned(), "x".to_owned())
        );
        // A field that does not parse is left for the user to correct.
        assert_eq!(carry_minute(daily, hourly, "soon", "05").1, "05");
    }

    fn form_text() -> FormText {
        FormText {
            title: "Eval summary".into(),
            prompt: "Summarize the evals.".into(),
            time: "19:14".into(),
            minute: "14".into(),
            hours: "4".into(),
            keep: "10".into(),
            deadline: "30".into(),
        }
    }

    #[test]
    fn the_form_names_the_first_field_to_correct() {
        let read = |change: fn(&mut FormText)| {
            let mut text = form_text();
            change(&mut text);
            read_form(CadenceKind::Daily, 0, &text)
        };
        assert_eq!(
            read(|_| {}),
            Ok(FormValues {
                cadence: Cadence::Daily {
                    hour: 19,
                    minute: 14
                },
                keep_runs: 10,
                deadline_minutes: 30
            })
        );
        let error = |change| read(change).unwrap_err();
        assert_eq!(
            error(|t| t.title = " ".into()),
            "Give the schedule a title."
        );
        assert_eq!(
            error(|t| t.prompt = "\n".into()),
            "Write the prompt each run starts with."
        );
        assert_eq!(
            error(|t| t.time = "7pm".into()),
            "Enter the time as HH:MM, such as 09:00."
        );
        assert_eq!(
            error(|t| t.keep = "0".into()),
            "Keep between 1 and 1000 runs."
        );
        assert_eq!(
            error(|t| t.deadline = "1441".into()),
            "Give each run between 1 and 1440 minutes."
        );
        let mut text = form_text();
        text.hours = "0".into();
        assert_eq!(
            read_form(CadenceKind::EveryHours, 0, &text).unwrap_err(),
            "Choose between 1 and 24 hours."
        );
        text.hours = "2".into();
        text.minute = "75".into();
        assert_eq!(
            read_form(CadenceKind::EveryHours, 0, &text).unwrap_err(),
            "Enter the minute past the hour, 0 to 59."
        );
    }

    #[test]
    fn a_refused_row_action_is_shown_under_its_row_until_it_no_longer_applies() {
        let summary = |id: Uuid, busy: bool| ScheduleSummary {
            schedule: Schedule {
                id,
                title: "Eval summary".into(),
                prompt: "Summarize.".into(),
                project_id: None,
                execution: ExecutionSettings::default(),
                cadence: Cadence::default(),
                enabled: true,
                next_due_at: None,
                keep_runs: DEFAULT_KEEP_RUNS,
                deadline_minutes: DEFAULT_DEADLINE_MINUTES,
                created_at: chrono::Utc::now(),
            },
            last_run: None,
            busy,
        };
        let (running, idle) = (Uuid::new_v4(), Uuid::new_v4());
        let mut ui = ScheduleUi::default();
        ui.loaded(vec![summary(running, true), summary(idle, false)]);
        ui.action_failed(running, "A run of this schedule is still going.".into());
        ui.action_failed(idle, "Turn on scheduled tasks first.".into());
        // The tab reads the schedules again right after the refusal: both stay.
        ui.loaded(vec![summary(running, true), summary(idle, false)]);
        assert_eq!(
            ui.notices.get(&running).map(|n| n.0.as_str()),
            Some("A run of this schedule is still going.")
        );
        assert!(ui.notices.contains_key(&idle));
        // Once the run is over, "still going" no longer applies.
        ui.loaded(vec![summary(running, false), summary(idle, false)]);
        assert!(!ui.notices.contains_key(&running));
        assert!(ui.notices.contains_key(&idle));
        // A deleted schedule takes its notice with it.
        ui.loaded(vec![summary(running, false)]);
        assert!(ui.notices.is_empty());
    }
}
