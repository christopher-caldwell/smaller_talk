use super::*;
use std::path::Path;

/// Progress of the one Gather logs run the app allows at a time.
pub(super) enum LogsNotice {
    Gathering { model: String },
    Saved(PathBuf),
    Failed(String),
}

impl ChatsView {
    pub(super) fn gathering_logs(&self) -> bool {
        matches!(self.logs, Some(LogsNotice::Gathering { .. }))
    }

    /// Has the chat's selected model anonymize its evidence, then shows the zip in Finder.
    pub(super) fn gather_logs(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_popup(window, cx);
        if self.gathering_logs() {
            return;
        }
        let settings = self
            .states
            .get(&id)
            .map(|s| s.preferences.execution.clone())
            .or_else(|| self.metadata.get(&id).map(|p| p.execution.clone()))
            .unwrap_or_default();
        let Some(model) = settings.model.clone() else {
            self.logs = Some(LogsNotice::Failed(
                "Choose a model for this chat before gathering logs.".into(),
            ));
            cx.notify();
            return;
        };
        self.logs = Some(LogsNotice::Gathering { model });
        let input = GatherLogsInput {
            chat_id: id,
            settings,
            private_terms: self.private_terms(id),
        };
        let service = self.services.diagnostics.clone();
        let sender = self.sender.clone();
        self.services.runtime.spawn(async move {
            let result = service.gather(input).await.map_err(|e| e.to_string());
            let _ = sender.send(UiEvent::LogsGathered(result));
        });
        cx.notify();
    }

    /// Folder, project, and account names the report must not contain.
    fn private_terms(&self, id: Uuid) -> Vec<String> {
        let mut terms = Vec::new();
        let mut add_path = |path: &Path| {
            terms.push(path.display().to_string());
            if let Some(name) = path.file_name() {
                terms.push(name.to_string_lossy().into_owned());
            }
        };
        add_path(&self.services.launch_folder);
        if let Some(home) = std::env::var_os("HOME") {
            add_path(Path::new(&home));
        }
        let workspace = self
            .states
            .get(&id)
            .map(|s| s.preferences.binding_workspace.clone())
            .or_else(|| self.metadata.get(&id).map(|p| p.binding_workspace.clone()))
            .flatten();
        if let Some(folder) = &workspace {
            add_path(folder);
        }
        for project in &self.projects {
            if let Some(folder) = &project.folder {
                add_path(folder);
            }
        }
        terms.extend(self.projects.iter().map(|p| p.name.clone()));
        terms
    }

    pub(super) fn logs_gathered(
        &mut self,
        result: Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        self.logs = Some(match result {
            Ok(path) => {
                cx.reveal_path(&path);
                LogsNotice::Saved(path)
            }
            Err(error) => LogsNotice::Failed(error),
        });
    }

    pub(super) fn render_logs_notice(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let notice = self.logs.as_ref()?;
        let (message, color) = match notice {
            LogsNotice::Gathering { model } => (
                format!("Gathering logs with {model}. This can take a few minutes…"),
                MUTED,
            ),
            LogsNotice::Saved(path) => (
                format!(
                    "Saved {} in {}. Review report.md before sharing.",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    path.parent()
                        .and_then(Path::file_name)
                        .unwrap_or_default()
                        .to_string_lossy(),
                ),
                TEXT,
            ),
            LogsNotice::Failed(error) => (format!("Couldn’t gather logs: {error}"), DANGER),
        };
        let mut row = row().px_4().py_2().gap_2().bg(rgb(PANEL)).child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_sm()
                .text_color(rgb(color))
                .child(message),
        );
        if let LogsNotice::Saved(path) = notice {
            let path = path.clone();
            row = row.child(
                button("show-logs", "Show in Finder")
                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
            );
        }
        if !self.gathering_logs() {
            row = row.child(
                button("dismiss-logs", "×").on_click(cx.listener(|this, _, _, cx| {
                    this.logs = None;
                    cx.notify();
                })),
            );
        }
        Some(row.into_any_element())
    }
}
