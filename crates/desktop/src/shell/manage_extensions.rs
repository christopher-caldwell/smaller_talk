//! `/extension`: the composer command and its review, list and confirm dialog. No model, shell
//! or package code is involved; see `docs/extension-install.md`.
use super::*;
use smaller_talk_infrastructure::{
    ChatBinding, Failure, Fetch, PackageSource, PackageState, Packages, Record, Review, Staged,
    fingerprint,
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
    waiting: Waiting,
    error: Option<String>,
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
        // Dropping a review removes its staged copy.
        self.manage.dialog = None;
        self.focus_composer = true;
        cx.notify();
    }

    /// The chat a new chat helper would be bound to.
    fn extension_inbox(&self, id: Uuid) -> Result<ChatBinding, String> {
        const OPEN: &str = "Open the saved project chat that should be the inbox, then run this again. A new chat is saved after its first message.";
        let chat = self
            .chats
            .iter()
            .find(|c| c.id == id)
            .filter(|_| !self.is_new_chat(id))
            .ok_or(OPEN)?;
        let project = self
            .states
            .get(&id)
            .filter(|s| s.loaded)
            .and_then(|s| s.preferences.project_id.clone())
            .or_else(|| self.metadata.get(&id).and_then(|m| m.project_id.clone()))
            .and_then(|p| self.projects.iter().find(|x| x.id.to_string() == p));
        let title: String = chat
            .title
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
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
                if chats
                    .find_chat(binding.chat)
                    .await
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    return Err("Its chat no longer exists. Uninstall it, then install again from the new inbox chat.".into());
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
                    Ok((staged, review, waiting)) => {
                        this.command_accepted(&origin, cx);
                        this.open_extension_dialog(
                            Dialog::Review(Box::new(Reviewing {
                                settings: review.settings.clone(),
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
                let off = if record.state == PackageState::Disabled {
                    " It stays disabled."
                } else {
                    ""
                };
                let notice = format!(
                    "{} {} is saved. It takes effect the next time you open Smaller Talk.{off}",
                    record.name, record.version
                );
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
                        .w(px(640.))
                        .max_w(gpui::relative(0.94))
                        .max_h(gpui::relative(0.9))
                        .overflow_y_scroll()
                        .p_4()
                        .rounded_md()
                        .bg(rgb(PANEL)),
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
            share,
            waiting,
            error,
        } = reviewing;
        let manifest = &staged.manifest;
        let update = review.is_update();
        // Replies saved for this chat go out again, however the package was removed before.
        let reconnect = review.reconnect || !update && !waiting.lines().is_empty();
        let title = format!(
            "{} {} {}",
            if update { "Update" } else { "Install" },
            manifest.name,
            manifest.version
        );
        let next = std::cell::Cell::new(0usize);
        let line = |text: String| {
            let n = next.get();
            next.set(n + 1);
            dialog_text(("review", n), text).text_sm()
        };
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(dialog_text("title", title))
            .child(dialog_detail(
                "origin",
                format!("{} · from {}", manifest.id, staged.source),
            ));
        if let Some(key) = &staged.key {
            let trust = if review.previous.is_some() {
                "Signature matches the pinned key"
            } else {
                "First signing key for this repository. Installing trusts it. Compare it with the author's"
            };
            card = card.child(line(format!("{trust}: {} ({key})", fingerprint(key))));
        }
        for setting in &manifest.settings {
            let value = settings
                .get(&setting.name)
                .map_or_else(|| "not chosen".into(), |p| p.display().to_string());
            let name = setting.name.clone();
            card = card.child(
                row()
                    .child(
                        dialog_text(
                            element_id("setting", &setting.name),
                            format!("{}: {value}", setting.label),
                        )
                        .flex_1()
                        .min_w(px(0.))
                        .text_sm(),
                    )
                    .child(
                        button(element_id("extension-setting", &setting.name), "Choose…")
                            .aria_label(format!("Choose {}", setting.label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.choose_extension_setting(name.clone(), cx)
                            })),
                    ),
            );
        }
        let [panel, chat] = review.programs(manifest, settings);
        if manifest.panel.is_some() {
            card = card
                .child(line("Panel, runs only when you open it:".into()))
                .child(dialog_detail("panel", panel));
        }
        if manifest.chat.is_some() {
            card = card
                .child(line(
                    "Chat helper, starts every time Smaller Talk opens:".into(),
                ))
                .child(dialog_detail("helper", chat));
        }
        card = card.child(line(
            "These programs run as your user without a sandbox. They can read and change your files and use the network.".into(),
        ));
        if let Some(binding) = &review.binding {
            let project = binding.project.as_ref().map_or_else(
                || "no project".to_owned(),
                |folder| {
                    format!(
                        "project “{}” ({})",
                        binding.project_name.as_deref().unwrap_or("unnamed"),
                        folder.display()
                    )
                },
            );
            card = card.child(line(format!(
                "Inbox: chat “{}” ({}), {project}. The helper can post there and receives your replies.",
                binding.chat_title, binding.chat
            )));
        }
        if manifest.chat.as_ref().is_some_and(|c| c.paired) {
            card = card
                .child(line(
                    "Paired: the helper can create chats and post in this project's chats. The panel sees the focused chat's title and id.".into(),
                ))
                .child(
                    row().child(
                        button(
                            "extension-share",
                            format!(
                                "Include its recent messages in model turns: {}",
                                if *share { "On" } else { "Off" }
                            ),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(Dialog::Review(review)) = &mut this.manage.dialog {
                                review.share = !review.share;
                                cx.notify();
                            }
                        })),
                    ),
                );
        }
        let warning = |text: String| line(text).text_color(rgb(DANGER));
        if reconnect {
            card = card.child(warning(
                "This reconnects a chat it used before. Saved replies can be delivered as soon as you next open Smaller Talk.".into(),
            ));
        } else if !update
            && let Some(old) = review.previous.as_ref().and_then(|p| p.binding.as_ref())
        {
            card = card.child(warning(format!(
                "It used “{}” before. That connection's saved replies stay there undelivered.",
                old.chat_title
            )));
        }
        card = card.children(waiting.lines().into_iter().map(line));
        if !review.changes.is_empty() {
            card = card
                .child(line("Changes from the installed copy:".into()))
                .children(
                    review
                        .changes
                        .iter()
                        .take(40)
                        .enumerate()
                        .map(|(n, c)| dialog_detail(("change", n), c.clone())),
                );
            if review.changes.len() > 40 {
                card = card.child(dialog_detail(
                    "more",
                    format!("…and {} more", review.changes.len() - 40),
                ));
            }
        }
        card = card.child(dialog_detail("when",
            "Nothing in the package has run. Changes take effect the next time you open Smaller Talk.",
        ));
        if let Some(error) = error {
            card = card.child(warning(error.clone()));
        }
        let ready = manifest
            .settings
            .iter()
            .all(|s| settings.contains_key(&s.name));
        let confirm = if reconnect {
            "Reconnect and install"
        } else if update {
            "Update"
        } else {
            "Install"
        };
        card.child(
            row().child(close_button("Cancel", cx)).child(
                button("extension-confirm", confirm)
                    .tab_stop(ready)
                    .text_color(rgb(if ready { TEXT } else { MUTED }))
                    .when(ready, |b| {
                        b.on_click(
                            cx.listener(|this, _, _, cx| this.install_reviewed_extension(cx)),
                        )
                    }),
            ),
        )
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
