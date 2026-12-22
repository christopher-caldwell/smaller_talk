//! `/extension`: the composer command and its review, list and confirm dialog. No model, shell
//! or package code is involved; see `docs/extension-install.md`.
use super::*;
use smaller_talk_infrastructure::{
    ChatBinding, Failure, Fetch, PackageSource, PackageState, Packages, Record, Review, Setting,
    SettingKind, Staged, fingerprint,
};

/// What the app hands the view so it can manage extensions.
pub(crate) struct ExtensionAdmin {
    pub packages: Arc<Packages>,
    pub chats: Arc<ChatService>,
    pub store: Arc<dyn ExtensionStore>,
    pub fetch: Arc<dyn Fetch + Send + Sync>,
    pub home: Option<PathBuf>,
    /// Records as this run started them, to say what waits for the next launch.
    pub started: Vec<Record>,
    pub problems: BTreeMap<String, String>,
    /// The chat helper this run started (`None` is the manual one) and why it is not running.
    pub helper: Option<(Option<String>, Failure)>,
}

#[derive(Default)]
pub(super) struct ManageUi {
    admin: Option<ExtensionAdmin>,
    pub(super) dialog: Option<Dialog>,
    /// A download, copy or lookup is under way.
    busy: bool,
    focus: Option<gpui::FocusHandle>,
    needs_focus: bool,
}

/// Replies and questions held for a chat helper's binding.
#[derive(Default, Clone)]
pub(super) struct Waiting {
    /// Saved answers the program has not acknowledged.
    replies: Vec<String>,
    questions: usize,
}

impl Waiting {
    fn lines(&self) -> Vec<String> {
        if self.replies.is_empty() && self.questions == 0 {
            return Vec::new();
        }
        let mut lines = vec![format!(
            "Waiting on this connection: {} saved {} not yet acknowledged, {} unanswered {}.",
            self.replies.len(),
            if self.replies.len() == 1 {
                "reply"
            } else {
                "replies"
            },
            self.questions,
            if self.questions == 1 {
                "question"
            } else {
                "questions"
            },
        )];
        lines.extend(
            self.replies
                .iter()
                .take(3)
                .map(|r| format!("• {}", r.chars().take(100).collect::<String>())),
        );
        lines
    }
}

pub(super) enum Dialog {
    List,
    Review(Box<Reviewing>),
    Confirm {
        record: Box<Record>,
        change: Change,
        waiting: Waiting,
    },
    Notice(String),
}

#[derive(Clone, Copy)]
pub(super) enum Change {
    Disable,
    Enable,
    Uninstall,
}

pub(super) struct Reviewing {
    staged: Staged,
    review: Review,
    settings: BTreeMap<String, PathBuf>,
    share: bool,
    details: bool,
    waiting: Waiting,
    error: Option<String>,
}

impl Reviewing {
    fn in_details(&self, setting: &Setting) -> bool {
        // If an existing file disappeared, prompt for a replacement instead of silently resetting it.
        if self.missing_saved_path(setting) {
            return false;
        }
        setting.optional
            || setting.kind == SettingKind::Executable
                && self.review.settings.contains_key(&setting.name)
    }

    fn missing_saved_path(&self, setting: &Setting) -> bool {
        !self.review.settings.contains_key(&setting.name)
            && self
                .review
                .previous
                .as_ref()
                .is_some_and(|p| p.settings.contains_key(&setting.name))
    }
}

/// The composer text a command came from, to clear once it is accepted.
#[derive(Clone)]
struct Origin {
    chat: Uuid,
    typed: String,
}

impl ChatsView {
    pub(crate) fn enable_extension_management(&mut self, admin: ExtensionAdmin) {
        // Keep past conversations readable without starting a helper. Never put
        // inactive requests into the live service's reply or model context.
        let active = self.extension.as_ref().map(|e| e.service.binding());
        let inactive: Vec<_> = admin
            .started
            .iter()
            .filter_map(|r| {
                Some(ExtensionBinding {
                    id: r.chat_helper.clone()?,
                    chat: r.binding.as_ref()?.chat,
                })
            })
            .filter(|b| Some(b) != active)
            .collect();
        if !inactive.is_empty() {
            let store = admin.store.clone();
            let sender = self.sender.clone();
            self.services.runtime.spawn(async move {
                let mut history = Vec::new();
                for binding in inactive {
                    match store
                        .requests(&binding, MAX_KEPT_REQUESTS as u32, None)
                        .await
                    {
                        Ok(rows) => history.extend(rows),
                        Err(e) => {
                            let _ = sender.send(UiEvent::StorageError(e.to_string()));
                        }
                    }
                }
                let _ = sender.send(UiEvent::InactiveHistory(history));
            });
        }
        self.manage.admin = Some(admin);
    }

    /// Installed ids, for completion.
    pub(super) fn managed_extension_ids(&self) -> Vec<String> {
        self.manage.admin.as_ref().map_or_else(Vec::new, |admin| {
            admin
                .packages
                .records()
                .0
                .into_iter()
                .filter(|r| r.state != PackageState::Uninstalled)
                .map(|r| r.id)
                .collect()
        })
    }

    pub(super) fn run_extension_command(
        &mut self,
        chat: Uuid,
        command: ExtensionCommand,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.states.get(&chat) else {
            return;
        };
        let origin = Origin {
            chat,
            typed: state.composer.read(cx).content(),
        };
        if self.manage.busy || self.manage.dialog.is_some() {
            return self.command_failed(
                &origin,
                "An extension command is already open.".into(),
                cx,
            );
        }
        let Some(admin) = &self.manage.admin else {
            return self.command_failed(&origin, "Extensions are not available.".into(), cx);
        };
        let (packages, home) = (admin.packages.clone(), admin.home.clone());
        match command {
            ExtensionCommand::List => {
                self.command_accepted(&origin, cx);
                self.open_extension_dialog(Dialog::List, cx);
            }
            ExtensionCommand::Install(Some(text)) => {
                match PackageSource::parse(&text, home.as_deref()) {
                    Ok(source) => self.review_extension(origin, source, None, cx),
                    Err(why) => self.command_failed(&origin, why, cx),
                }
            }
            ExtensionCommand::Install(None) => {
                let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Review extension".into()),
                });
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(mut paths))) = chosen.await else {
                        return;
                    };
                    if let Some(path) = paths.pop() {
                        let _ = this.update(cx, |this, cx| {
                            let source = PackageSource::Folder { path };
                            this.review_extension(origin, source, None, cx);
                        });
                    }
                })
                .detach();
            }
            ExtensionCommand::Update(id) => {
                match packages
                    .record(&id)
                    .filter(|r| r.state != PackageState::Uninstalled)
                {
                    Some(record) => {
                        self.review_extension(origin, record.source, Some(record.id), cx)
                    }
                    None => self.command_failed(&origin, not_managed(&packages, &id), cx),
                }
            }
            ExtensionCommand::Uninstall(id) => {
                match packages
                    .record(&id)
                    .filter(|r| r.state != PackageState::Uninstalled)
                {
                    Some(record) => {
                        self.confirm_extension(Some(origin), record, Change::Uninstall, cx)
                    }
                    None => self.command_failed(&origin, not_managed(&packages, &id), cx),
                }
            }
        }
    }

    fn command_failed(&mut self, origin: &Origin, why: String, cx: &mut Context<Self>) {
        if let Some(state) = self.states.get_mut(&origin.chat) {
            state.error = Some(why);
        }
        cx.notify();
    }

    /// Clear the command, unless the composer has since changed.
    fn command_accepted(&mut self, origin: &Origin, cx: &mut Context<Self>) {
        if let Some(state) = self.states.get_mut(&origin.chat) {
            state.error = None;
            if state.composer.read(cx).content() == origin.typed {
                state.composer.update(cx, |e, cx| e.reset(cx));
                self.draft_changed(origin.chat, cx);
            }
        }
        cx.notify();
    }

    fn open_extension_dialog(&mut self, dialog: Dialog, cx: &mut Context<Self>) {
        self.popup = None;
        self.focus_composer = false;
        self.manage.dialog = Some(dialog);
        self.manage.needs_focus = true;
        cx.notify();
    }

    pub(super) fn close_extension_dialog(&mut self, cx: &mut Context<Self>) {
        if self.manage.busy && matches!(self.manage.dialog, Some(Dialog::Review(_))) {
            return;
        }
        // Dropping a review removes its staged copy.
        self.manage.dialog = None;
        self.focus_composer = true;
        cx.notify();
    }

    /// The chat a new chat helper would be bound to.
    fn extension_inbox(&self, id: Uuid) -> Result<ChatBinding, String> {
        let title = if self.is_new_chat(id) {
            "New chat"
        } else {
            &self
                .chats
                .iter()
                .find(|c| c.id == id)
                .ok_or("Open a chat and try again.")?
                .title
        };
        let project = self
            .states
            .get(&id)
            .filter(|s| s.loaded)
            .and_then(|s| s.preferences.project_id.clone())
            .or_else(|| self.metadata.get(&id).and_then(|m| m.project_id.clone()))
            .and_then(|p| self.projects.iter().find(|x| x.id.to_string() == p));
        let title: String = title.chars().filter(|c| !c.is_control()).take(80).collect();
        Ok(ChatBinding {
            chat: id,
            chat_title: if title.trim().is_empty() {
                "Chat".into()
            } else {
                title
            },
            project_name: project.map(|p| p.name.clone()),
            project: project
                .and_then(|p| p.folder.clone())
                .filter(|f| f.is_absolute() && f.is_dir()),
        })
    }

    /// Copy or download, then show the review. `update` is the id that must come back.
    fn review_extension(
        &mut self,
        origin: Origin,
        source: PackageSource,
        update: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let inbox = self.extension_inbox(origin.chat);
        let draft = self.is_new_chat(origin.chat).then_some(origin.chat);
        let Some(admin) = &self.manage.admin else {
            return;
        };
        let (packages, fetch, store, chats) = (
            admin.packages.clone(),
            admin.fetch.clone(),
            admin.store.clone(),
            admin.chats.clone(),
        );
        let runtime = self.services.runtime.clone();
        let work = runtime.clone().spawn(async move {
            let (staged, review) = runtime
                .spawn_blocking(move || {
                    let staged = packages.stage(&source, fetch.as_ref())?;
                    if update.is_some_and(|id| id != staged.manifest.id) {
                        return Err("The source now holds a different extension.".to_owned());
                    }
                    let review = packages.review(&staged, inbox)?;
                    Ok((staged, review))
                })
                .await
                .map_err(|e| e.to_string())??;
            let mut waiting = Waiting::default();
            if let (Some(binding), Some(helper)) = (&review.binding, &staged.manifest.chat) {
                if draft != Some(binding.chat) && chats
                    .find_chat(binding.chat)
                    .await
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    return Err("The original chat was deleted. Uninstall the extension, then install it again from another chat.".into());
                }
                waiting = waiting_on(store.as_ref(), &helper.id, binding.chat).await?;
            }
            Ok::<_, String>((staged, review, waiting))
        });
        self.manage.busy = true;
        self.command_notices
            .insert(origin.chat, "Reading the extension…".into());
        cx.spawn(async move |this, cx| {
            let result = work.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.manage.busy = false;
                this.command_notices.remove(&origin.chat);
                match result {
                    Ok((staged, mut review, waiting)) => {
                        if review
                            .previous
                            .as_ref()
                            .and_then(|p| p.skills.as_ref())
                            .is_none()
                        {
                            for (provider, choice) in &mut review.skills {
                                if let Some(selected) = choice {
                                    *selected = matches!(
                                        this.provider_status.get(provider),
                                        Some(
                                            ProviderReadiness::Ready | ProviderReadiness::SignedOut
                                        )
                                    );
                                }
                            }
                        }
                        this.command_accepted(&origin, cx);
                        this.open_extension_dialog(
                            Dialog::Review(Box::new(Reviewing {
                                settings: review.settings.clone(),
                                details: false,
                                share: review.is_update()
                                    && review
                                        .previous
                                        .as_ref()
                                        .is_some_and(|p| p.share_thread_history),
                                staged,
                                review,
                                waiting,
                                error: None,
                            })),
                            cx,
                        );
                    }
                    Err(why) => this.command_failed(&origin, why, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_extension_setting(&mut self, name: String, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = chosen.await else {
                return;
            };
            if let Some(path) = paths.pop() {
                let _ = this.update(cx, |this, cx| this.set_extension_setting(name, path, cx));
            }
        })
        .detach();
    }

    fn set_extension_setting(&mut self, name: String, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(Dialog::Review(review)) = &mut self.manage.dialog {
            let manifest = &review.staged.manifest;
            if let Some(setting) = manifest.settings.iter().find(|s| s.name == name) {
                match setting.check(&path) {
                    Ok(()) => {
                        review.settings.insert(name, path);
                        review.error = None;
                    }
                    Err(why) => review.error = Some(why),
                }
            }
        }
        cx.notify();
    }

    fn install_reviewed_extension(&mut self, cx: &mut Context<Self>) {
        if self.manage.busy {
            return;
        }
        if let Some(Dialog::Review(review)) = &self.manage.dialog
            && let Some(binding) = &review.review.binding
            && self.is_new_chat(binding.chat)
        {
            let id = binding.chat;
            if self.extension_inbox(id).ok().as_ref().map(|b| &b.project) != Some(&binding.project)
                || self
                    .session
                    .new_chat
                    .as_ref()
                    .is_some_and(|d| d.submitted.is_some())
            {
                self.manage.dialog = Some(Dialog::Notice(
                    "The chat changed. Start the installation again.".into(),
                ));
                return;
            }
            let preferences = self.states[&id].preferences.clone();
            let chat = smaller_talk_application::NewChat {
                id,
                title: review.staged.manifest.name.clone(),
                created_at: chrono::Utc::now(),
                binding: None,
            };
            let chats = self.services.chats.clone();
            self.manage.busy = true;
            let work = self
                .services
                .runtime
                .spawn(async move { chats.create_configured_chat(chat, Some(preferences)).await });
            cx.spawn(async move |this, cx| {
                let result = work
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()));
                let _ = this.update(cx, |this, cx| {
                    this.manage.busy = false;
                    match result {
                        Ok(chat) => {
                            this.session.new_chat = None;
                            this.chats.insert(0, chat);
                            this.save_session();
                            this.draft_changed(id, cx);
                            this.install_reviewed_extension(cx);
                        }
                        Err(why) => {
                            if let Some(Dialog::Review(review)) = &mut this.manage.dialog {
                                review.error = Some(why);
                            }
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }
        let Some(admin) = &self.manage.admin else {
            return;
        };
        let Some(Dialog::Review(review)) = &mut self.manage.dialog else {
            return;
        };
        match admin.packages.install(
            &review.staged,
            &review.review,
            review.settings.clone(),
            review.share,
        ) {
            Ok(record) => {
                let verb = if review.review.is_update() {
                    "updated"
                } else {
                    "installed"
                };
                let next = if record.state == PackageState::Disabled {
                    "It stays turned off.".to_owned()
                } else if let Some(panel) = &review.staged.manifest.panel {
                    format!(
                        "Quit and reopen Smaller Talk, then choose Pane layout → Open {}.",
                        panel.name
                    )
                } else {
                    "Quit and reopen Smaller Talk to start using it.".to_owned()
                };
                let notice = format!("{} is {verb}. {next}", record.name);
                self.manage.dialog = Some(Dialog::Notice(notice));
            }
            Err(why) => review.error = Some(why),
        }
        cx.notify();
    }

    /// Show what is waiting before disconnecting or reconnecting. Turning a package off or on
    /// with nothing waiting needs no question.
    fn confirm_extension(
        &mut self,
        origin: Option<Origin>,
        record: Record,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        let Some(admin) = &self.manage.admin else {
            return;
        };
        let store = admin.store.clone();
        let held = record.chat_helper.clone().zip(record.binding.clone());
        let work = self.services.runtime.spawn(async move {
            match held {
                Some((helper, binding)) => waiting_on(store.as_ref(), &helper, binding.chat).await,
                None => Ok(Waiting::default()),
            }
        });
        self.manage.busy = true;
        cx.spawn(async move |this, cx| {
            let result = work.await.map_err(|e| e.to_string()).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.manage.busy = false;
                let waiting = match result {
                    Ok(waiting) => waiting,
                    Err(why) => {
                        match &origin {
                            Some(origin) => this.command_failed(origin, why, cx),
                            None => this.open_extension_dialog(Dialog::Notice(why), cx),
                        }
                        return;
                    }
                };
                if let Some(origin) = &origin {
                    this.command_accepted(origin, cx);
                }
                let quiet = waiting.lines().is_empty();
                let confirm = Dialog::Confirm {
                    record: Box::new(record),
                    change,
                    waiting,
                };
                this.open_extension_dialog(confirm, cx);
                if quiet && !matches!(change, Change::Uninstall) {
                    this.apply_extension_change(cx);
                }
            });
        })
        .detach();
    }

    fn apply_extension_change(&mut self, cx: &mut Context<Self>) {
        let (Some(admin), Some(Dialog::Confirm { record, change, .. })) =
            (&self.manage.admin, &self.manage.dialog)
        else {
            return;
        };
        let (result, next) = match change {
            Change::Enable => (admin.packages.set_enabled(&record.id, true), Dialog::List),
            Change::Disable => (admin.packages.set_enabled(&record.id, false), Dialog::List),
            Change::Uninstall => (
                admin.packages.uninstall(&record.id),
                Dialog::Notice(format!(
                    "{} is uninstalled. Its helpers stop when you quit. Independent runs may continue.",
                    record.name
                )),
            ),
        };
        self.manage.dialog = Some(match result {
            Ok(()) => next,
            Err(why) => Dialog::Notice(why),
        });
        cx.notify();
    }

    pub(super) fn render_extension_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.manage.dialog.as_ref()?;
        let focus = self
            .manage
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        if std::mem::take(&mut self.manage.needs_focus) {
            focus.focus(window, cx);
        }
        let review_open = matches!(self.manage.dialog, Some(Dialog::Review(_)));
        let body = match self.manage.dialog.as_ref()? {
            Dialog::List => self.render_extension_list(cx),
            Dialog::Review(review) => self.render_extension_review(review, cx),
            Dialog::Confirm {
                record,
                change,
                waiting,
            } => render_confirm(record, *change, waiting, cx),
            Dialog::Notice(text) => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(dialog_text("notice", text.clone()))
                .child(row().child(close_button("Done", cx))),
        };
        Some(
            div()
                .id("extension-dialog")
                .track_focus(&focus)
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000088))
                .child(
                    body.id("extension-dialog-card")
                        .max_w(gpui::relative(0.94))
                        .max_h(gpui::relative(0.9))
                        .when(!review_open, |card| {
                            card.w(px(640.))
                                .overflow_y_scroll()
                                .p_4()
                                .rounded_md()
                                .bg(rgb(PANEL))
                        })
                        .when(review_open, |card| {
                            card.w(px(484.))
                                .rounded_xl()
                                .bg(rgb(BACKGROUND))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .shadow_lg()
                        }),
                )
                .into_any_element(),
        )
    }

    fn extension_rows(&self) -> Vec<(String, Option<Record>)> {
        let Some(admin) = &self.manage.admin else {
            return Vec::new();
        };
        let connected = self
            .extension
            .as_ref()
            .is_some_and(|e| e.connection == ExtensionConnection::Connected);
        let failure = admin
            .helper
            .as_ref()
            .filter(|_| !connected)
            .and_then(|(id, failure)| {
                Some((
                    id.clone(),
                    failure.lock().unwrap_or_else(|e| e.into_inner()).clone()?,
                ))
            });
        let (records, unreadable) = admin.packages.records();
        let manual = admin.packages.manual();
        let mut rows = Vec::new();
        for panel in manual.panels {
            let name = panel.name.map_or_else(
                || "Panel that cannot be used".to_owned(),
                |n| format!("{n} (panel)"),
            );
            rows.push((format!("{name} · {} · Manual", panel.id), None));
        }
        if let Some(chat) = manual.chat {
            let mut text = format!(
                "Chat helper · {} · Manual",
                chat.id.as_deref().unwrap_or("unreadable")
            );
            if let Some((None, why)) = &failure {
                text = format!("{text}\nLast problem: {why}");
            }
            rows.push((text, None));
        }
        for record in records {
            if record.state == PackageState::Uninstalled {
                continue;
            }
            let mut status = if record.state == PackageState::Enabled {
                "Enabled"
            } else {
                "Disabled"
            }
            .to_owned();
            if admin.started.iter().find(|r| r.id == record.id) != Some(&record) {
                status.push_str(" · takes effect next launch");
            }
            let mut text = format!(
                "{} · {} · {} · {status}\n{}",
                record.name, record.id, record.version, record.source
            );
            let helper_problem = failure
                .as_ref()
                .filter(|(id, _)| id.as_deref() == Some(record.id.as_str()))
                .map(|(_, why)| why);
            if let Some(why) = admin.problems.get(&record.id).or(helper_problem) {
                text = format!("{text}\nProblem at startup: {why}");
            }
            rows.push((text, Some(record)));
        }
        rows.extend(unreadable.into_iter().map(|why| (why, None)));
        rows
    }

    fn render_extension_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let rows = self.extension_rows();
        let mut list = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(dialog_text("title", "Extensions"));
        if rows.is_empty() {
            list = list.child(dialog_detail(
                "empty",
                "None yet. Use /extension install with a folder or a GitHub URL.",
            ));
        }
        for (i, (text, record)) in rows.into_iter().enumerate() {
            let mut line = row().id(("extension-row", i)).child(
                div().flex_1().min_w(px(0.)).flex().flex_col().children(
                    text.lines()
                        .enumerate()
                        .map(|(n, l)| dialog_text(("detail", n), l).text_sm()),
                ),
            );
            if let Some(record) = record {
                let change = if record.state == PackageState::Enabled {
                    Change::Disable
                } else {
                    Change::Enable
                };
                let label = match change {
                    Change::Disable => "Disable",
                    _ => "Enable",
                };
                line = line.child(
                    button(element_id("extension-toggle", &record.id), label)
                        .aria_label(format!("{label} {}", record.name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.manage.busy {
                                this.confirm_extension(None, record.clone(), change, cx);
                            }
                        })),
                );
            }
            list = list.child(line);
        }
        list.child(row().child(close_button("Done", cx)))
    }

    fn render_extension_review(&self, reviewing: &Reviewing, cx: &mut Context<Self>) -> gpui::Div {
        let Reviewing {
            staged,
            review,
            settings,
            details,
            waiting,
            error,
            ..
        } = reviewing;
        let manifest = &staged.manifest;
        let update = review.is_update();
        let reconnect = review.reconnect || !update && !waiting.lines().is_empty();
        let verb = if update { "Update" } else { "Install" };
        let source = match &staged.source {
            PackageSource::Github { owner, .. } => format!("{owner} on GitHub"),
            PackageSource::Folder { path } => format!(
                "Local folder · {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
        };
        let title = format!("{verb} {}", manifest.name);
        let mut body = div()
            .id("review-body")
            .min_h(px(0.))
            .overflow_y_scroll()
            .px_5()
            .pt_5()
            .pb_3()
            .child(
                dialog_text("title", title)
                    .text_size(px(19.))
                    .font_weight(gpui::FontWeight::SEMIBOLD),
            )
            .child(
                dialog_detail(
                    "origin",
                    format!("Version {}  ·  {source}", manifest.version),
                )
                .text_size(px(13.))
                .mt_1()
                .tooltip(hint(staged.source.to_string())),
            );

        if let Some(description) = &manifest.description {
            body = body.child(
                dialog_text("description", description.clone())
                    .text_sm()
                    .mt_4(),
            );
        }
        if !review.skills.is_empty() {
            let mut choices = row().gap_3();
            for (&provider, &choice) in &review.skills {
                let label = provider.label();
                let Some(checked) = choice else {
                    choices = choices.child(settings::caption(format!("{label} unavailable")));
                    continue;
                };
                let selector = match provider {
                    Provider::Codex => "skill-codex",
                    Provider::Claude => "skill-claude",
                };
                choices = choices.child(
                    settings::control(selector, cx, move |this, _, cx| {
                        if let Some(Dialog::Review(current)) = &mut this.manage.dialog {
                            current.review.skills.insert(provider, Some(!checked));
                            current.error = None;
                            cx.notify();
                        }
                    })
                    .debug_selector(move || selector.into())
                    .role(gpui::Role::CheckBox)
                    .aria_label(format!("Install skill for {label}"))
                    .aria_toggled(if checked {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(30.))
                    .px_1()
                    .child(
                        div()
                            .size(px(16.))
                            .rounded_sm()
                            .border_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_color(rgb(if checked { ACCENT } else { MUTED }))
                            .when(checked, |d| {
                                d.bg(rgb(ACCENT))
                                    .text_color(rgb(SELECTED_INK))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child("✓")
                            }),
                    )
                    .child(label),
                );
            }
            let section = settings::surface()
                .mt_3()
                .px_3()
                .py_2()
                .gap_1()
                .child(
                    dialog_text("install-skill", "Install assistant skill")
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM),
                )
                .child(settings::caption(
                    "Available in all projects, even outside Smaller Talk.",
                ))
                .child(choices)
                .when(review.skills.values().any(Option::is_none), |s| {
                    s.child(settings::caption(
                        "Existing skills are left alone. You can still install the extension.",
                    ))
                });
            body = body.child(section);
        }
        let mut missing = manifest
            .settings
            .iter()
            .filter(|s| !settings.contains_key(&s.name));
        if missing.clone().any(|s| reviewing.missing_saved_path(s)) {
            body = body.child(
                dialog_text(
                    "missing-file",
                    "A file you chose earlier is missing. Choose it again to keep your setup.",
                )
                .text_size(px(13.))
                .mt_3(),
            );
        } else if missing.any(|s| !s.optional && s.kind == SettingKind::Executable) {
            body = body.child(
                dialog_text(
                    "missing-tool",
                    "We couldn’t find the software below. Choose it if it’s on your Mac, or install it first and try again.",
                )
                .text_size(px(13.))
                .mt_3(),
            );
        }
        body = body.children(self.extension_fields(reviewing, cx));
        let access = match (&manifest.chat, &review.binding) {
            (Some(chat), Some(binding)) if chat.paired => {
                let project = binding.project_name.as_deref().unwrap_or("this project");
                format!(
                    "{} can create chats in {project}, post updates and receive your replies.",
                    manifest.name
                )
            }
            (Some(_), Some(binding)) => format!(
                "{} can post in “{}” and receive your replies.",
                manifest.name, binding.chat_title
            ),
            _ => "The panel runs only when you open it.".to_owned(),
        };
        body = body.child(dialog_text("access", access).text_size(px(13.)).mt_3());
        if reviewing.share && manifest.chat.as_ref().is_some_and(|c| c.paired) {
            body = body.child(
                dialog_text(
                    "shared",
                    "When you message your assistant in a chat this extension creates, it will also see recent updates and replies.",
                )
                .text_size(px(13.))
                .mt_2(),
            );
        }
        let trust = if manifest.chat.is_some() {
            "This extension starts with Smaller Talk. It can read and change files on your Mac and use the internet."
        } else {
            "This extension can read and change files on your Mac and use the internet."
        };
        body = body.child(dialog_detail("trust", trust).text_size(px(13.)).mt_3());
        if update {
            let summary = if review.changes == ["No changes"] {
                "No files have changed."
            } else {
                "See details for changes to the installed files."
            };
            body = body.child(dialog_detail("updates", summary).text_size(px(13.)).mt_2());
        }
        if reconnect {
            body = body.child(
                dialog_text(
                    "reconnect",
                    "Reconnecting can send saved replies as soon as you reopen Smaller Talk.",
                )
                .text_sm()
                .mt_2()
                .text_color(rgb(DANGER)),
            );
        } else if !update
            && let Some(old) = review.previous.as_ref().and_then(|p| p.binding.as_ref())
        {
            body = body.child(
                dialog_text(
                    "previous",
                    format!(
                        "Saved replies in the previous chat, “{}”, will stay there unsent.",
                        old.chat_title
                    ),
                )
                .text_sm()
                .mt_2()
                .text_color(rgb(DANGER)),
            );
        }
        body = body.children(
            waiting
                .lines()
                .into_iter()
                .enumerate()
                .map(|(n, l)| dialog_text(("waiting", n), l).text_sm().mt_2()),
        );
        let label = if *details {
            "Hide details"
        } else {
            "Show details"
        };
        body = body.child(
            row().mt_2().child(
                compact_button("extension-details", "")
                    .debug_selector(|| "extension-details".into())
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .aria_label(label)
                    .aria_expanded(*details)
                    .child(icon(if *details { "chevron-down" } else { "chevron" }).size(px(12.)))
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(Dialog::Review(review)) = &mut this.manage.dialog {
                            review.details = !review.details;
                            cx.notify();
                        }
                    })),
            ),
        );
        if *details {
            body = body.child(self.extension_details(reviewing, cx));
        }
        let ready = manifest.settings.iter().all(|s| {
            settings.contains_key(&s.name) || (s.optional && !reviewing.missing_saved_path(s))
        });
        let confirm = if reconnect {
            "Reconnect and install"
        } else {
            verb
        };
        div()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
            .when_some(error.as_ref(), |card, why| {
                card.child(
                    dialog_text("error", why.clone())
                        .text_sm()
                        .px_5()
                        .pb_2()
                        .text_color(rgb(DANGER)),
                )
            })
            .child(
                row()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(quiet_border())
                    .px_5()
                    .py_3()
                    .child(
                        dialog_detail("when", "Reopen Smaller Talk to finish.")
                            .text_size(px(12.))
                            .flex_1()
                            .min_w(px(0.)),
                    )
                    .child(close_button("Cancel", cx))
                    .child(
                        button_with_hover(
                            "extension-confirm",
                            confirm,
                            if ready { NAV_SELECTED } else { COMPOSER },
                        )
                        .debug_selector(|| "extension-confirm".into())
                        .bg(rgb(if ready { ACCENT } else { COMPOSER }))
                        .text_color(rgb(if ready { SELECTED_INK } else { MUTED }))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .focus(|b| b.bg(rgb(ACCENT)).border_color(rgb(TEXT)))
                        .tab_stop(ready)
                        .when(!ready, |b| {
                            b.cursor_default()
                                .aria_description("Choose the required files first.")
                        })
                        .when(ready, |b| {
                            b.on_click(
                                cx.listener(|this, _, _, cx| this.install_reviewed_extension(cx)),
                            )
                        }),
                    ),
            )
    }

    fn extension_fields(&self, reviewing: &Reviewing, cx: &Context<Self>) -> Option<gpui::Div> {
        let manifest = &reviewing.staged.manifest;
        let settings = &reviewing.settings;
        let mut fields = settings::surface().mt_4();
        let mut count = 0;
        for setting in &manifest.settings {
            // Keep detected tools out of the way. A required choice never disappears after picking a file.
            if reviewing.in_details(setting) {
                continue;
            }
            let name = setting.name.clone();
            let path = settings.get(&name);
            fields = fields
                .when(count > 0, |f| f.child(settings::separator()))
                .child(
                    settings::setting_row()
                        .child(
                            dialog_text(element_id("setting", &name), setting.label.clone())
                                .text_size(px(13.))
                                .flex_1()
                                .min_w(px(0.)),
                        )
                        .when_some(path, |row, path| {
                            row.child(
                                dialog_detail(
                                    element_id("value", &name),
                                    path.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                )
                                .text_size(px(13.))
                                .max_w(gpui::relative(0.48))
                                .truncate()
                                .tooltip(hint(path.display().to_string())),
                            )
                        })
                        .child(self.setting_picker(&name, &setting.label, path.is_some(), cx)),
                );
            count += 1;
        }
        (count > 0).then_some(fields)
    }

    fn setting_picker(
        &self,
        name: &str,
        label: &str,
        chosen: bool,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let name = name.to_owned();
        let verb = if chosen { "Change" } else { "Choose" };
        compact_button(element_id("extension-setting", &name), format!("{verb}…"))
            .aria_label(format!("{verb} {label}"))
            .when(!chosen, |button| button.text_color(rgb(ACCENT)))
            .flex_shrink_0()
            .bg(rgb(COMPOSER))
            .on_click(
                cx.listener(move |this, _, _, cx| this.choose_extension_setting(name.clone(), cx)),
            )
    }

    fn extension_details(&self, reviewing: &Reviewing, cx: &Context<Self>) -> gpui::Div {
        let Reviewing {
            staged,
            review,
            settings,
            ..
        } = reviewing;
        let manifest = &staged.manifest;
        let mut id = 0usize;
        let mut detail = |label: &str, text: String| {
            id += 1;
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w(px(0.))
                .child(
                    dialog_text(("detail-label", id), label)
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::MEDIUM),
                )
                .child(dialog_detail(("detail-value", id), text).text_size(px(12.)))
        };
        let mut info = settings::surface()
            .debug_selector(|| "extension-technical".into())
            .mt_1()
            .p_3()
            .gap_3();
        if manifest.chat.as_ref().is_some_and(|c| c.paired) {
            info = info.child(settings::toggle_row(
                "extension-share", "Include updates when I ask my assistant",
                "In chats this extension creates, send recent updates and your replies to the assistant with your message.",
                Some(reviewing.share), cx, |this, _, cx| {
                    if let Some(Dialog::Review(review)) = &mut this.manage.dialog {
                        review.share = !review.share;
                        cx.notify();
                    }
                }).px_0().py_0());
        }
        if let Some(description) = staged.skill_description() {
            info = info.child(detail(
                "Assistant skill",
                format!("${} — {description}", manifest.id),
            ));
        }
        if let Some(binding) = &review.binding {
            info = info.child(detail("Default chat", binding.chat_title.clone()));
        }
        for setting in &manifest.settings {
            let path = settings.get(&setting.name);
            let value = path.map_or_else(|| "Optional".to_owned(), |p| p.display().to_string());
            if reviewing.in_details(setting) {
                let name = setting.name.clone();
                info = info.child(
                    row()
                        .child(detail(&setting.label, value).flex_1())
                        .when(setting.optional && path.is_some(), |r| {
                            r.child(
                                compact_button(element_id("clear-setting", &name), "Clear")
                                    .aria_label(format!("Clear {}", setting.label))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(Dialog::Review(review)) =
                                            &mut this.manage.dialog
                                        {
                                            review.settings.remove(&name);
                                            review.error = None;
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(self.setting_picker(
                            &setting.name,
                            &setting.label,
                            path.is_some(),
                            cx,
                        )),
                );
            } else if path.is_some() {
                info = info.child(detail(&setting.label, value));
            }
        }
        info = info
            .child(detail("Source", staged.source.to_string()))
            .child(detail("Extension ID", manifest.id.clone()));
        if let Some(key) = &staged.key {
            let trust = if review.previous.is_some() {
                "The signature matches the original key."
            } else {
                "Compare this with the author’s key. Installing trusts this key for future updates."
            };
            info = info.child(detail(
                "Signing key",
                format!("{trust}\n{}\n{key}", fingerprint(key)),
            ));
        }
        if let Some(description) = staged.skill_description() {
            info = info.child(detail(
                "Assistant skill",
                format!("${} — {description}", manifest.id),
            ));
        }
        if let Some(binding) = &review.binding {
            if let Some(project) = &binding.project {
                info = info.child(detail("Project folder", project.display().to_string()));
            }
            info = info.child(detail("Default chat ID", binding.chat.to_string()));
        }
        if manifest.chat.as_ref().is_some_and(|c| c.paired) {
            info = info.child(
                dialog_detail(
                    "panel-access",
                    "The panel can see the active chat’s title and ID.",
                )
                .text_size(px(12.)),
            );
        }
        let [panel, chat] = review.programs(manifest, settings);
        if manifest.panel.is_some() {
            info = info.child(detail("When you open the panel", panel));
        }
        if manifest.chat.is_some() {
            info = info.child(detail("When Smaller Talk starts", chat));
        }
        if !review.changes.is_empty() {
            info = info.child(detail("Changes", review.changes.join("\n")));
        }
        info
    }
}

fn dialog_text(
    id: impl Into<gpui::ElementId>,
    text: impl Into<String>,
) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    div()
        .id(id)
        .role(gpui::Role::Label)
        .aria_label(text.clone())
        .child(text)
}

fn dialog_detail(
    id: impl Into<gpui::ElementId>,
    text: impl Into<String>,
) -> gpui::Stateful<gpui::Div> {
    dialog_text(id, text).text_sm().text_color(rgb(MUTED))
}

fn close_button(label: &'static str, cx: &mut Context<ChatsView>) -> impl IntoElement {
    button("extension-close", label)
        .on_click(cx.listener(|this, _, _, cx| this.close_extension_dialog(cx)))
}

fn render_confirm(
    record: &Record,
    change: Change,
    waiting: &Waiting,
    cx: &mut Context<ChatsView>,
) -> gpui::Div {
    let (verb, effect) = match change {
        Change::Uninstall => (
            "Uninstall",
            "Removes its panel and chat helper. Chats, settings, source files, tools and workflow data are kept. A running copy continues until you quit, and independent runs are not stopped.",
        ),
        Change::Disable => (
            "Disable",
            "It stays connected until you quit. After that, saved replies wait until you enable it again.",
        ),
        Change::Enable => (
            "Enable",
            "Saved replies can be delivered as soon as you next open Smaller Talk.",
        ),
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(dialog_text("title", format!("{verb} {}?", record.name)))
        .child(dialog_text("effect", effect).text_sm())
        .children(
            waiting
                .lines()
                .into_iter()
                .enumerate()
                .map(|(n, l)| dialog_text(("waiting", n), l).text_sm()),
        )
        .child(
            row().child(close_button("Cancel", cx)).child(
                button("extension-confirm", verb)
                    .on_click(cx.listener(|this, _, _, cx| this.apply_extension_change(cx))),
            ),
        )
}

async fn waiting_on(
    store: &dyn ExtensionStore,
    helper: &str,
    chat: Uuid,
) -> Result<Waiting, String> {
    let binding = ExtensionBinding {
        id: helper.to_owned(),
        chat,
    };
    let replies = store
        .unacknowledged(&binding)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Waiting {
        replies: replies.into_iter().map(|(_, answer)| answer).collect(),
        questions: store
            .open_questions(&binding)
            .await
            .map_err(|e| e.to_string())?,
    })
}

fn not_managed(packages: &Packages, id: &str) -> String {
    let manual = packages.manual();
    if manual.panels.iter().any(|p| p.id == id)
        || manual
            .chat
            .is_some_and(|c| c.id.as_deref() == Some(id) || c.panel.as_deref() == Some(id))
    {
        format!("{id} is set up manually. Smaller Talk leaves its files alone.")
    } else {
        format!("No installed extension is named {id}.")
    }
}

#[cfg(test)]
mod tests;
