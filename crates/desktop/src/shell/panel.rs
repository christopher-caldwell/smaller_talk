//! Local panels in the browser pane. See `docs/local-panel.md`.
//!
//! The user installs a panel by writing `panels/<id>.json`; the Pane layout menu lists what was
//! found at startup. Choosing one starts its program for the focused chat's project and, once the
//! program reports a loopback address, shows that page in the same pane the browser uses. The app
//! knows nothing about what a panel does. It trusts only the program's validated stdout: the page
//! has no way to reach the host. An explicitly paired program may also open a known thread.
//!
//! One panel instance at a time, owned by the chat it was opened for. It stays open while that chat
//! is visible in any pane, and what it sends goes only to that chat. Paired panels can opt into
//! project scope, which rebinds them once their chat is off screen.
//! Drafts and thread navigation must match both the instance and current focus.
use super::*;
use smaller_talk_infrastructure::{PanelConversation, PanelEvent, PanelManifest, PanelProcess};

pub(crate) struct PanelUi {
    installed: Vec<PanelManifest>,
    session: Option<PanelSession>,
    /// The number of the last panel started, so a late event from an earlier one is recognised.
    instances: u64,
    pub(super) edit: Option<model_notes::Editing>,
    pub(super) expanded: Option<String>,
}

struct PanelSession {
    instance: u64,
    id: String,
    name: String,
    chat: Uuid,
    process: PanelProcess,
    marks: Option<Vec<String>>,
    review: Option<(String, usize)>,
    generation: u64,
    model_view: bool,
    focus: Option<u64>,
    waiting: Option<String>,
    /// The page has been shown. Drafts are refused before that.
    ready: bool,
    _events: gpui::Task<()>,
}

impl PanelUi {
    pub fn new(installed: Vec<PanelManifest>) -> Self {
        Self {
            installed,
            session: None,
            instances: 0,
            edit: None,
            expanded: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.installed.is_empty()
    }

    pub fn len(&self) -> usize {
        self.installed.len()
    }

    pub fn installed(&self) -> &[PanelManifest] {
        &self.installed
    }

    /// What the menu's entry for `id` says.
    pub fn menu_label(&self, manifest: &PanelManifest) -> String {
        match &self.session {
            Some(session) if session.id == manifest.id && session.ready => {
                format!("Close {}", manifest.name)
            }
            Some(session) if session.id == manifest.id => {
                format!("Close {} (starting…)", manifest.name)
            }
            _ => format!("Open {}", manifest.name),
        }
    }
}

impl ChatsView {
    pub(super) fn panel_is_open(&self) -> bool {
        self.panel.session.is_some()
    }

    /// Whether `chat` is in any pane, focused or not.
    fn chat_visible(&self, chat: Uuid) -> bool {
        self.panes.pane_of(chat).is_some()
    }

    pub(super) fn sync_model_marks(&mut self) {
        let panes = &self.panes;
        let Some(session) = self
            .panel
            .session
            .as_mut()
            .filter(|s| s.model_view && s.ready && panes.pane_of(s.chat).is_some())
        else {
            return;
        };
        let Some(state) = self.states.get(&session.chat).filter(|s| s.loaded) else {
            return;
        };
        let keys: Vec<_> = state
            .panel_context
            .iter()
            .filter_map(model_notes::note)
            .filter_map(|n| n.marker().map(str::to_owned))
            .collect();
        if session.marks.as_ref() == Some(&keys) {
            return;
        }
        session.process.model_marks(
            &keys,
            session.review.as_ref().map(|(k, n)| (k.as_str(), *n)),
            session.generation,
        );
        session.marks = Some(keys);
    }

    pub(crate) fn review_model_note(
        &mut self,
        chat: Uuid,
        key: String,
        number: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active() != Some(chat) {
            return;
        }
        if self.panel.session.is_none() {
            self.toggle_panel("model-view", window, cx);
        }
        if let Some(session) = self
            .panel
            .session
            .as_mut()
            .filter(|s| s.chat == chat && s.model_view)
        {
            session.generation += 1;
            session.review = Some((key, number));
            session.marks = None;
            self.sync_model_marks();
        } else if self.banner.is_none() {
            self.banner = Some("Open Model View in this chat to review the annotation.".into());
        }
        cx.notify();
    }

    /// The name shown in the pane while a panel is in it. When another pane has focus it also
    /// says which chat the panel belongs to.
    pub(super) fn panel_name(&self) -> Option<String> {
        let session = self.panel.session.as_ref()?;
        if self.active() == Some(session.chat) {
            return Some(session.name.clone());
        }
        let title = self
            .chats
            .iter()
            .find(|c| c.id == session.chat)
            .map_or_else(|| "New chat".into(), |c| self.display_title(c));
        Some(format!("{} · for {title}", session.name))
    }

    /// True if the panel should close because its chat left the screen. Focusing another
    /// visible pane changes nothing.
    pub(super) fn panel_chat_changed(&mut self) -> bool {
        let Some(s) = self.panel.session.as_ref() else {
            return false;
        };
        if self.chat_visible(s.chat) {
            return false;
        }
        match self.active() {
            Some(chat) => !self.rebind_panel(chat),
            None => true,
        }
    }

    /// Move an opted-in panel to `chat`, only within its original paired project. Queued
    /// commands are invalidated before the new conversation is exposed to the helper.
    fn rebind_panel(&mut self, chat: Uuid) -> bool {
        let Some(s) = self.panel.session.as_ref() else {
            return false;
        };
        if s.chat == chat {
            return true;
        }
        let Some(focus) = s.focus else { return false };
        if self.panel_target_for(Some(chat), &s.id).is_err() {
            return false;
        }
        let context = self.panel_chat(chat);
        let s = self.panel.session.as_mut().unwrap();
        s.chat = chat;
        s.waiting = None;
        s.focus = Some(focus + 1);
        s.process.focus_changed(focus + 1, context);
        self.browser.clear_error();
        true
    }

    pub(super) fn open_waiting_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &self.panel.session else { return };
        if !self.chat_visible(s.chat) {
            return;
        }
        let Some(thread) = s.waiting.clone() else {
            return;
        };
        let Some(ext) = &self.extension else { return };
        if !ext
            .requests
            .iter()
            .any(|r| r.thread.as_ref() == Some(&thread) && self.metadata.contains_key(&r.chat))
        {
            return;
        }
        let id = s.id.clone();
        self.panel.session.as_mut().unwrap().waiting = None;
        if let Err(reason) = self.open_panel_thread(&id, thread, None, window, cx) {
            self.browser.set_error(reason.into());
        }
    }

    /// Ask the running panel's program to finish and forget it. True if there was one.
    pub(super) fn end_panel_session(&mut self) -> bool {
        match self.panel.session.take() {
            Some(session) => {
                session.process.close();
                true
            }
            None => false,
        }
    }

    /// For quitting: the running program, to wait for it briefly.
    pub(crate) fn take_panel_process(&mut self) -> Option<PanelProcess> {
        self.panel.session.take().map(|session| session.process)
    }

    pub(super) fn attach_draft_context(
        &mut self,
        chat: Uuid,
        source: String,
        title: String,
        text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self
            .states
            .get_mut(&chat)
            .filter(|s| s.loaded && !s.queue_edit_pending)
        else {
            return false;
        };
        if !state
            .panel_context
            .iter()
            .any(|item| item.source == source && item.text == text && item.title == title)
        {
            state.panel_context.push(smaller_talk_domain::PanelContext {
                id: Uuid::new_v4().to_string(),
                source,
                title,
                text,
            });
            self.draft_changed(chat, cx);
        }
        // Never move the keys away from another pane the user has focused.
        if self.active() == Some(chat) {
            self.focus_composer = self.panel.edit.is_none();
        }
        cx.notify();
        true
    }

    fn paired_panel(&self, id: &str) -> bool {
        self.extension
            .as_ref()
            .is_some_and(|ext| ext.service.panel() == Some(id))
    }

    fn panel_chat(&self, chat: Uuid) -> Option<(Uuid, String)> {
        self.chats
            .iter()
            .find(|c| c.id == chat)
            .map(|c| (chat, c.title.chars().take(160).collect()))
    }

    fn panel_conversation(
        &self,
        id: &str,
        chat: Uuid,
        selected: Option<String>,
    ) -> Option<PanelConversation> {
        let ext = self
            .extension
            .as_ref()
            .filter(|e| e.service.panel() == Some(id))?;
        let mut threads = Vec::new();
        for request in ext.requests.iter().rev().filter(|r| r.chat == chat) {
            if let Some(thread) = &request.thread
                && !threads.contains(thread)
            {
                threads.push(thread.clone());
                if threads.len() == 128 {
                    break;
                }
            }
        }
        Some(PanelConversation {
            chat: self.panel_chat(chat),
            threads,
            selected,
        })
    }

    /// The focused chat and its project folder, if a panel may open for it.
    pub(super) fn panel_target(&self, panel: &str) -> Result<(Uuid, PathBuf), String> {
        self.panel_target_for(self.active(), panel)
    }

    fn panel_target_for(&self, chat: Option<Uuid>, panel: &str) -> Result<(Uuid, PathBuf), String> {
        let chat = chat
            .filter(|chat| self.states.contains_key(chat))
            .ok_or("Open a project chat to use a panel.")?;
        let state = &self.states[&chat];
        let project_id = if state.loaded || self.is_new_chat(chat) {
            state.preferences.project_id.as_deref()
        } else {
            self.metadata
                .get(&chat)
                .and_then(|m| m.project_id.as_deref())
        };
        let project = project_id
            .and_then(|id| self.projects.iter().find(|p| p.id.to_string() == id))
            .ok_or("A panel needs a chat that belongs to a project.")?;
        if self.paired_panel(panel) {
            let bound = self.extension.as_ref().unwrap().service.binding().chat;
            if self
                .metadata
                .get(&bound)
                .and_then(|p| p.project_id.as_deref())
                != Some(project.id.to_string().as_str())
            {
                return Err("Open this panel in its connected project.".into());
            }
        }
        match &project.folder {
            Some(folder) if folder.is_absolute() && folder.is_dir() => Ok((chat, folder.clone())),
            _ => Err(format!(
                "Project “{}” has no folder that exists.",
                project.name
            )),
        }
    }

    /// The menu entry: open the panel, or close it if it is the one open.
    pub(super) fn toggle_panel(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        match &self.panel.session {
            Some(session) if session.id == id => {
                self.close_panel(window, cx, None);
                return;
            }
            Some(_) => {
                self.banner = Some("Close the open panel first.".into());
                cx.notify();
                return;
            }
            None if self.browser_is_open() => {
                self.banner = Some("Close the browser before opening a panel.".into());
                cx.notify();
                return;
            }
            None => {}
        }
        let Some(manifest) = self.panel.installed.iter().find(|m| m.id == id).cloned() else {
            return;
        };
        match self.panel_target(id) {
            Ok((chat, project)) => self.start_panel(manifest, chat, project, None, window, cx),
            Err(why) => self.banner = Some(why),
        }
        cx.notify();
    }

    fn start_panel(
        &mut self,
        manifest: PanelManifest,
        chat: Uuid,
        project: PathBuf,
        selected: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panel.instances += 1;
        let instance = self.panel.instances;
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let process = PanelProcess::start_for_chat(
            &self.services.runtime,
            manifest.clone(),
            project,
            // Paired panels already use the conversation protocol for saved chats.
            (!self.paired_panel(&manifest.id)).then_some(chat),
            self.panel_conversation(&manifest.id, chat, selected),
            move |event| {
                let _ = sender.send(event);
            },
        );
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.panel_event(instance, event, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self.panel.session = Some(PanelSession {
            instance,
            id: manifest.id.clone(),
            name: manifest.name,
            chat,
            process,
            marks: None,
            review: None,
            generation: 0,
            model_view: manifest.include_chat_id
                && manifest.id == "model-view"
                && !self.paired_panel(&manifest.id),
            focus: None,
            waiting: None,
            ready: false,
            _events: events,
        });
    }

    /// Apply what panel `instance` reported, unless it is not the current panel or its chat is
    /// no longer on screen. Everything is applied to that chat, whichever pane has focus.
    pub(super) fn panel_event(
        &mut self,
        instance: u64,
        event: PanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel_chat_changed() {
            self.close_panel(window, cx, None);
            return;
        }
        let Some(session) = self
            .panel
            .session
            .as_ref()
            .filter(|s| s.instance == instance)
        else {
            return;
        };
        let (chat, name, ready) = (session.chat, session.name.clone(), session.ready);
        let workspace =
            matches!(event, PanelEvent::WorkspaceReady(_)) && self.paired_panel(&session.id);
        match event {
            PanelEvent::Ready(url) | PanelEvent::WorkspaceReady(url) if !ready => {
                match self.show_panel_page(&url, window, cx) {
                    Ok(()) => {
                        if let Some(session) = &mut self.panel.session {
                            session.ready = true;
                            session.focus = workspace.then_some(0);
                        }
                    }
                    Err(why) => {
                        self.close_panel(window, cx, Some(format!("Could not open {name}: {why}")))
                    }
                }
            }
            PanelEvent::Ready(_) | PanelEvent::WorkspaceReady(_) => {}
            PanelEvent::OpenThread {
                thread,
                request,
                focus,
            } => {
                if focus != session.focus {
                    return;
                }
                if !ready || !self.paired_panel(&session.id) {
                    return;
                }
                let id = session.id.clone();
                self.browser.clear_error();
                if focus.is_some() && request.is_none() && thread != "inbox" {
                    self.panel.session.as_mut().unwrap().waiting = Some(thread);
                    self.open_waiting_thread(window, cx);
                    return;
                }
                self.panel.session.as_mut().unwrap().waiting = None;
                if let Err(reason) = self.open_panel_thread(&id, thread, request, window, cx) {
                    self.browser.set_error(reason.into());
                }
            }
            PanelEvent::Draft(text) if ready && session.focus.is_none() => {
                let quote = super::extension::quoted_text("Text from", &name, "local panel", &text);
                if !self.append_quote_to_draft(chat, &quote, window, cx) {
                    self.banner = Some(format!(
                        "{name}: the draft could not take that text. Try again in a moment."
                    ));
                }
            }
            PanelEvent::Context {
                title,
                text,
                focus,
                prompt,
            } if ready => {
                if session.focus != focus {
                    self.browser.set_error(
                        "The active chat changed. Attach again in the intended chat.".into(),
                    );
                    return;
                }
                if !self.attach_draft_context(chat, name.clone(), title, text, cx) {
                    self.banner =
                        Some(format!("{name}: the draft is busy. Try again in a moment."));
                } else if let Some(prompt) = prompt
                    && self.states[&chat].composer.read(cx).text().is_empty()
                {
                    self.append_quote_to_draft(chat, &prompt, window, cx);
                }
            }
            PanelEvent::Draft(_) | PanelEvent::Context { .. } => {}
            PanelEvent::Error(text) => {
                if self.browser_is_open() {
                    self.browser.set_error(text);
                } else {
                    self.banner = Some(format!("{name}: {text}"));
                }
            }
            PanelEvent::Ended(why) => {
                self.close_panel(window, cx, Some(format!("{name}: {why}.")));
            }
        }
        cx.notify();
    }

    fn open_panel_thread(
        &mut self,
        panel: &str,
        thread: String,
        request: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let waiting = "Chat is still connecting. Try again in a moment.";
        let ext = self.extension.as_ref().ok_or(waiting)?;
        let key = (thread != "inbox").then_some(thread.as_str());
        let target = if key.is_none() {
            ext.service.binding().chat
        } else {
            ext.requests
                .iter()
                .find(|r| r.thread.as_deref() == key)
                .ok_or(waiting)?
                .chat
        };
        let owner = self.panel.session.as_ref().ok_or(waiting)?.chat;
        let (_, project) = self
            .panel_target_for(Some(owner), panel)
            .map_err(|_| "Open this panel in its connected project.")?;
        let bound = ext.service.binding().chat;
        let target_project = self
            .metadata
            .get(&target)
            .and_then(|p| p.project_id.as_ref())
            .ok_or(waiting)?;
        if self
            .metadata
            .get(&bound)
            .and_then(|p| p.project_id.as_ref())
            != Some(target_project)
            || self.chat_archived(target)
        {
            return Err("The conversation is no longer available in this project.");
        }
        if let Some(id) = &request
            && !ext
                .open_questions(target)
                .any(|r| r.thread.as_deref() == key && &r.id == id)
        {
            return Err(waiting);
        }
        if target == owner {
            if self.active() != Some(target) {
                self.open_chat(target, None, cx);
            }
        } else {
            let rebind = self
                .panel
                .session
                .as_ref()
                .is_some_and(|s| s.focus.is_some());
            let manifest = self
                .panel
                .installed
                .iter()
                .find(|m| m.id == panel)
                .cloned()
                .ok_or(waiting)?;
            if !rebind {
                self.close_panel(window, cx, None);
            }
            // The panel navigates its own pane, not whichever one has focus.
            if let Some(pane) = self.panes.pane_of(owner) {
                self.panes.focus(pane);
            }
            self.open_chat(target, None, cx);
            if !rebind {
                self.start_panel(manifest, target, project, Some(thread), window, cx);
            } else if !self.rebind_panel(target) {
                self.close_panel(window, cx, None);
            }
        }
        if let Some(id) = request {
            self.open_extension_reply(id, window, cx);
        }
        Ok(())
    }

    /// Close the panel's pane and its program. `reason` is shown if there is one.
    pub(super) fn close_panel(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        reason: Option<String>,
    ) {
        // close_browser ends the session even during startup and discards its URL.
        self.close_browser(window, cx);
        if let Some(reason) = reason {
            self.banner = Some(reason);
        }
        cx.notify();
    }

    #[cfg(not(test))]
    fn show_panel_page(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.attach_host(url, window, cx)
    }

    /// Tests have no native window to put a web view in.
    #[cfg(test)]
    fn show_panel_page(
        &mut self,
        _: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::run_blocks::tests::{Harness, click, wait};
    use gpui::TestAppContext;
    use std::path::Path;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/local_panel.py");

    struct Installed {
        _dir: tempfile::TempDir,
        state: PathBuf,
        project: PathBuf,
    }

    impl Installed {
        fn new(mode: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let state = dir.path().join("state");
            let project = dir.path().join("project").join("deep");
            std::fs::create_dir_all(&state).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            std::fs::write(state.join("mode"), mode).unwrap();
            Self {
                state,
                project: project.canonicalize().unwrap(),
                _dir: dir,
            }
        }

        fn manifest(&self) -> PanelManifest {
            PanelManifest {
                id: "fixture".into(),
                name: "Fixture $name".into(),
                command: FIXTURE.into(),
                include_chat_id: false,
                icon: Default::default(),
                args: vec![self.state.display().to_string()],
            }
        }

        fn inject(&self, text: &str) {
            use std::io::Write;
            let line = serde_json::json!({"type": "draft", "text": text});
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.state.join("inject.jsonl"))
                .unwrap();
            writeln!(file, "{line}").unwrap();
        }
    }

    /// A view whose chat belongs to a project with a real folder.
    fn open<'a>(
        harness: &mut Harness,
        installed: &Installed,
        cx: &'a mut TestAppContext,
    ) -> (Entity<ChatsView>, &'a mut gpui::VisualTestContext) {
        let (view, cx) = harness.open("Hello", cx);
        let chat = harness.chat;
        let (project, folder) = (Uuid::new_v4(), installed.project.clone());
        view.update(cx, |v, _| {
            v.projects = vec![Project {
                id: project,
                name: "Work".into(),
                folder: Some(folder),
            }];
            v.states.get_mut(&chat).unwrap().preferences.project_id = Some(project.to_string());
            v.panel = PanelUi::new(vec![installed.manifest()]);
        });
        (view, cx)
    }

    fn toggle(view: &Entity<ChatsView>, cx: &mut gpui::VisualTestContext) {
        view.update_in(cx, |v, window, cx| v.toggle_panel("fixture", window, cx));
    }

    fn ready(view: &Entity<ChatsView>, cx: &mut gpui::VisualTestContext) {
        wait(view, cx, |v| {
            v.panel.session.as_ref().is_some_and(|s| s.ready)
        });
    }

    fn draft(view: &Entity<ChatsView>, cx: &mut gpui::VisualTestContext, chat: Uuid) -> String {
        view.read_with(cx, |v, cx| v.states[&chat].composer.read(cx).content())
    }

    fn eventually(what: &str, check: impl Fn() -> bool) {
        for _ in 0..400 {
            if check() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}");
    }

    #[gpui::test]
    fn model_note_edit_preserves_geometry_and_composer(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);
        let store = installed
            .state
            .canonicalize()
            .unwrap()
            .join("ModelView/ChatHistory");
        let dir = store.join("Selections");
        std::fs::create_dir_all(&dir).unwrap();
        use sha2::{Digest, Sha256};
        let packet = serde_json::json!({
            "version": 2, "edit":2, "mesh":"mesh", "model": "mount",
            "picks": [{"ref": "mount/2/bushing/bore"}], "comment": "Original"
        });
        let key = format!("{:x}", Sha256::digest(packet.to_string()));
        let original = dir.join(format!("{}.json", &key[..24]));
        std::fs::write(&original, packet.to_string()).unwrap();
        view.update_in(cx, |v, window, cx| {
            v.states[&chat]
                .composer
                .update(cx, |c, cx| c.set_content("Overall".into(), window, cx));
            use sqlx::ConnectOptions;
            v.services.runtime.block_on(async {
                let mut db = sqlx::sqlite::SqliteConnectOptions::new().filename(store.join("models.sqlite3")).create_if_missing(true).connect().await.unwrap();
                sqlx::raw_sql("CREATE TABLE bindings(chat TEXT,model TEXT);
                    CREATE TABLE versions(model TEXT,v INTEGER,mesh TEXT);
                    INSERT INTO versions VALUES ('mount',2,'mesh');").execute(&mut db).await.unwrap();
                sqlx::query("INSERT INTO bindings VALUES (?, 'mount')").bind(chat.to_string()).execute(&mut db).await.unwrap();
            });
            v.panel = PanelUi::new(vec![PanelManifest {
                id:"model-view".into(), name:"Model View".into(), command:"/usr/bin/python3".into(),
                args:vec!["/app/panel.py".into(),"--store".into(),store.display().to_string()],include_chat_id:true,
                icon: Default::default(),
            }]);
            let text = format!("Bearing mount · v2 · bushing · bore. Read the local model context at \"{}\" and follow its guide.\nComment: Original",original.display());
            for title in ["One", "Two"] {
                assert!(v.attach_draft_context(
                    chat,
                    "Model View".into(),
                    title.into(),
                    text.clone(),
                    cx
                ));
            }
            let key = v.states[&chat].panel_context[0].id.clone();
            for save in [false, true] {
                v.edit_model_note(chat, key.clone(), window, cx);
                let editor = v.panel.edit.as_ref().unwrap().editor.clone();
                assert_eq!(editor.read(cx).content(), "Original");
                editor.update(cx, |c, cx| {
                    c.set_content("New diameter\n16 mm".into(), window, cx)
                });
                v.finish_model_note(save, cx);
                assert!(v.panel.edit.is_none());
                if !save {
                    assert_eq!(v.states[&chat].panel_context[0].text, text);
                }
            }
            let items = &v.states[&chat].panel_context;
            assert_eq!(items[1].text, text);
            let path = items[0].text.split('"').nth(1).unwrap();
            let read = |path| {
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).unwrap()
            };
            assert_eq!(read(original), packet);
            let mut expected = packet;
            expected["comment"] = "New diameter\n16 mm".into();
            assert_eq!(read(installed.project.join(path)), expected);
            let mut outgoing = v.states[&chat].composer.read(cx).draft(vec![]);
            assert_eq!(outgoing.text, "Overall");
            v.attach_annotations(chat, &mut outgoing);
            assert!(outgoing.text.contains("History/Selections/"));
            assert!(outgoing.text.contains("Comment: New diameter\n> 16 mm"));
            let shown = model_notes::display(&outgoing.text);
            assert!(
                shown.contains("New diameter")
                    && shown.contains("Original")
                    && shown.contains("Overall")
            );
            assert!(!shown.contains("History/") && !shown.contains("Comment:"));
        });
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn opening_a_paired_thread_switches_to_the_right_question_without_sending(
        cx: &mut TestAppContext,
    ) {
        use smaller_talk_application::{ExtensionBinding, ExtensionService, WorkspaceWrites};
        use smaller_talk_domain::{ExtensionThread, IncomingRequest, RequestKind};
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let bound = harness.chat;
        let service = Arc::new(
            ExtensionService::new(
                harness.store.clone(),
                ExtensionBinding {
                    id: "paired".into(),
                    chat: bound,
                },
                mpsc::unbounded_channel().0,
            )
            .paired_with(Some("fixture".into())),
        );
        harness.services.extension = Some(service.clone());
        let (view, cx) = open(&mut harness, &installed, cx);
        let project = view.update(cx, |v, _| {
            v.metadata
                .insert(bound, v.states[&bound].preferences.clone());
            v.projects[0].clone()
        });
        let target = harness.runtime.block_on(async {
            harness.store.save_project(&project).await.unwrap();
            harness
                .store
                .save_preferences(
                    bound,
                    &ChatPreferences {
                        project_id: Some(project.id.to_string()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            for (id, key, destination) in [
                ("q1", "a", None),
                ("q2", "b", Some(bound)),
                ("q3", "c", Some(bound)),
            ] {
                let mut q =
                    IncomingRequest::new(id, RequestKind::Question, "Helper", "Which?").unwrap();
                q.thread = Some(ExtensionThread {
                    key: key.into(),
                    destination,
                    title: "Separate chat".into(),
                });
                service.receive(q).await.unwrap();
            }
            service.requests(50).await.unwrap()[0].chat
        });
        view.update(cx, |v, _| {
            v.extension_event(smaller_talk_application::ExtensionEvent::Requests(bound))
        });
        wait(&view, cx, |v| {
            v.metadata.contains_key(&target) && v.states[&bound].extension_rows.len() == 2
        });
        toggle(&view, cx);
        ready(&view, cx);
        let activate = |key: &str, id: &str, cx: &mut gpui::VisualTestContext| {
            view.update_in(cx, |v, window, cx| {
                let instance = v.panel.session.as_ref().unwrap().instance;
                v.panel_event(
                    instance,
                    PanelEvent::OpenThread {
                        focus: None,
                        thread: key.into(),
                        request: Some(id.into()),
                    },
                    window,
                    cx,
                );
            });
        };
        activate("a", "q3", cx);
        assert_eq!(view.read_with(cx, |v, _| v.active()), Some(bound));
        activate("c", "q3", cx);
        view.read_with(cx, |v, _| {
            assert_eq!(v.extension.as_ref().unwrap().recipient(bound), Some("q3"))
        });
        activate("a", "q1", cx);
        ready(&view, cx);
        wait(&view, cx, |v| {
            v.active() == Some(target) && v.states[&target].loaded
        });
        view.read_with(cx, |v, _| {
            assert_eq!(v.states[&target].extension_rows.len(), 1);
            assert_eq!(v.extension.as_ref().unwrap().recipient(target), Some("q1"));
            assert_eq!(v.panel.session.as_ref().unwrap().chat, target);
            assert_eq!(
                v.panel_conversation("fixture", target, None)
                    .unwrap()
                    .threads,
                ["a"]
            );
        });
        view.update(cx, |v, cx| {
            v.panel.session.as_mut().unwrap().focus = Some(0);
            v.split_pane(panes::Axis::Row, cx);
            v.open_chat(bound, None, cx);
            // Its chat is still in the other pane, so focus alone rebinds nothing.
            assert!(!v.panel_chat_changed());
            assert_eq!(v.panel.session.as_ref().unwrap().chat, target);
            v.close_pane(v.panes.pane_of(target).unwrap(), cx);
            assert!(!v.panel_chat_changed());
            let session = v.panel.session.as_ref().unwrap();
            assert_eq!(session.chat, bound);
            assert_eq!(session.focus, Some(1));
        });
        view.update_in(cx, |v, window, cx| {
            let instance = v.panel.session.as_ref().unwrap().instance;
            let draft = |focus| PanelEvent::Context {
                focus: Some(focus),
                prompt: Some("Explain this change".into()),
                title: "Change".into(),
                text: "New text".into(),
            };
            v.panel_event(instance, draft(0), window, cx);
            assert!(v.states[&bound].panel_context.is_empty());
            v.panel_event(instance, draft(1), window, cx);
            assert_eq!(v.states[&bound].panel_context.len(), 1);
            assert_eq!(
                v.states[&bound].composer.read(cx).text(),
                "Explain this change"
            );
        });
        toggle(&view, cx);
        view.update(cx, |v, cx| v.new_chat_in_project(project.id, cx));
        view.read_with(cx, |v, _| {
            let (chat, _) = v.panel_target("fixture").unwrap();
            assert!(
                v.panel_conversation("fixture", chat, None)
                    .unwrap()
                    .chat
                    .is_none()
            );
            assert_eq!(v.panel_target("unpaired").unwrap().0, chat);
        });
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn a_panel_adds_text_to_the_draft_without_sending_and_closes_cleanly(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);
        let attachment = smaller_talk_domain::Attachment {
            id: "a1".into(),
            name: "notes.txt".into(),
            path: "/nonexistent/notes.txt".into(),
            mime_type: "text/plain".into(),
            byte_len: 1,
            preview_path: None,
        };
        view.update_in(cx, |v, window, cx| {
            v.states.get_mut(&chat).unwrap().attachments = vec![attachment.clone()];
            v.states[&chat]
                .composer
                .update(cx, |c, cx| c.set_content("my draft".into(), window, cx));
        });
        toggle(&view, cx);
        ready(&view, cx);
        // The program was told this chat's project folder and nothing else.
        let received = installed.state.join("received.jsonl");
        eventually("the open line", || {
            std::fs::read_to_string(&received).is_ok_and(|s| s.contains('\n'))
        });
        let open: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&received).unwrap().trim()).unwrap();
        assert_eq!(
            open,
            serde_json::json!({"type": "open", "protocol": 1, "project": installed.project})
        );

        installed.inject("Item 1\n$review and [$x](/y)\n\nItem 2");
        for _ in 0..400 {
            cx.run_until_parked();
            if draft(&view, cx, chat).len() > "my draft".len() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            draft(&view, cx, chat),
            "my draft\n\nText from Fixture \\$name (local panel):\n> Item 1\n> \\$review and [\\$x](/y)\n>\n> Item 2\n\n"
        );
        view.read_with(cx, |v, _| {
            // Attachments stay, nothing was queued or sent, and the panel is still open.
            assert_eq!(v.states[&chat].attachments, [attachment]);
            assert!(v.panel_is_open());
        });
        assert!(harness.sent().is_empty());

        // Closing the pane ends the session and the program sees its input close.
        view.update_in(cx, |v, window, cx| v.close_browser(window, cx));
        view.read_with(cx, |v, _| assert!(!v.panel_is_open()));
        eventually("stdin to close", || installed.state.join("closed").exists());
        // What it says afterwards goes nowhere.
        installed.inject("late");
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        assert!(!draft(&view, cx, chat).contains("late"));
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn titled_drafts_are_quoted_only_on_send(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);
        toggle(&view, cx);
        ready(&view, cx);
        view.update_in(cx, |v, window, cx| {
            v.states[&chat]
                .composer
                .update(cx, |c, cx| c.set_content("Question?".into(), window, cx));
            let instance = v.panel.session.as_ref().unwrap().instance;
            for _ in 0..2 {
                v.panel_event(
                    instance,
                    PanelEvent::Context {
                        focus: None,
                        prompt: None,
                        title: "Item".into(),
                        text: "line one\n$tool".into(),
                    },
                    window,
                    cx,
                );
            }
            assert_eq!(v.states[&chat].panel_context.len(), 1);
            let mut outgoing = v.states[&chat].composer.read(cx).draft(vec![]);
            v.attach_annotations(chat, &mut outgoing);
            assert_eq!(
                outgoing.text,
                "Question?\n\nText from Fixture \\$name (local panel):\n> line one\n> \\$tool"
            );
            assert_eq!(
                v.annotations_enqueued(chat, false).as_deref(),
                Some("Question?")
            );
            assert_eq!(v.states[&chat].panel_context.len(), 1);
        });
        toggle(&view, cx);
        assert_eq!(draft(&view, cx, chat), "Question?");
        assert!(harness.sent().is_empty());
        view.update_in(cx, |v, _, cx| {
            let settings = &mut v.states.get_mut(&chat).unwrap().preferences.execution;
            settings.model = Some("fixture".into());
            v.provider_status
                .insert(settings.provider, ProviderReadiness::Ready);
            v.send(chat, cx);
            assert!(
                v.states[&chat].enqueue_pending,
                "{:?}",
                v.states[&chat].error
            );
        });
        wait(&view, cx, |v| v.states[&chat].panel_context.is_empty());
        assert_eq!(draft(&view, cx, chat), "");
        assert_eq!(
            harness.sent(),
            ["Question?\n\nText from Fixture \\$name (local panel):\n> line one\n> \\$tool"]
        );
    }

    #[gpui::test]
    fn a_panel_is_bound_to_its_chat_and_instance(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let chat = harness.chat;
        let other = harness
            .runtime
            .block_on(harness.services.chats.create_empty_chat())
            .unwrap()
            .id;
        let (view, cx) = open(&mut harness, &installed, cx);
        toggle(&view, cx);
        ready(&view, cx);
        let first = view.read_with(cx, |v, _| v.panel.session.as_ref().unwrap().instance);

        view.update_in(cx, |v, window, cx| {
            for popup in [
                Popup::Models,
                Popup::Attachments,
                Popup::Effort,
                Popup::Permissions,
            ] {
                v.open_picker(popup, window, cx);
                v.sync_browser(false, window, cx);
                assert!(!v.browser_covered(false));
                assert_eq!(v.panel.session.as_ref().unwrap().instance, first);
                v.dismiss_popup(window, cx);
            }
        });

        // Moving to another chat closes the panel and its program.
        view.update_in(cx, |v, window, cx| {
            v.open_chat(other, None, cx);
            v.sync_browser(false, window, cx);
        });
        wait(&view, cx, |v| v.states.contains_key(&other));
        view.update_in(cx, |v, window, cx| v.sync_browser(false, window, cx));
        view.read_with(cx, |v, _| {
            assert_eq!(v.active(), Some(other));
            assert!(!v.panel_is_open());
        });
        eventually("stdin to close", || installed.state.join("closed").exists());

        // A late event from the closed panel changes nothing, in either chat.
        view.update_in(cx, |v, window, cx| {
            v.panel_event(first, PanelEvent::Draft("stale".into()), window, cx)
        });
        assert_eq!(draft(&view, cx, other), "");
        assert_eq!(draft(&view, cx, chat), "");

        // A new panel for the first chat is a new instance; the old number stays dead.
        view.update(cx, |v, cx| v.open_chat(chat, None, cx));
        view.update_in(cx, |v, window, cx| v.toggle_panel("fixture", window, cx));
        ready(&view, cx);
        let second = view.read_with(cx, |v, _| v.panel.session.as_ref().unwrap().instance);
        assert_ne!(first, second);
        view.update_in(cx, |v, window, cx| {
            v.panel_event(first, PanelEvent::Draft("stale".into()), window, cx)
        });
        assert_eq!(draft(&view, cx, chat), "");
        view.update_in(cx, |v, window, cx| {
            v.panel_event(second, PanelEvent::Draft("fresh".into()), window, cx)
        });
        assert!(draft(&view, cx, chat).contains("> fresh"));
        view.update_in(cx, |v, window, cx| v.close_panel(window, cx, None));
        assert!(harness.sent().is_empty());
    }

    fn another_chat(harness: &Harness) -> Uuid {
        harness
            .runtime
            .block_on(harness.services.chats.create_empty_chat())
            .unwrap()
            .id
    }

    /// Split the window, show `chat` in the new pane and leave that pane focused.
    fn split_with(view: &Entity<ChatsView>, cx: &mut gpui::VisualTestContext, chat: Uuid) {
        view.update_in(cx, |v, window, cx| {
            v.split_pane(panes::Axis::Row, cx);
            v.sync_browser(false, window, cx);
            // An empty pane has focus, and the panel's chat is still on screen.
            assert!(v.panel_is_open());
            v.open_chat(chat, None, cx);
        });
        wait(view, cx, |v| v.states.get(&chat).is_some_and(|s| s.loaded));
    }

    fn attach(
        view: &Entity<ChatsView>,
        cx: &mut gpui::VisualTestContext,
        instance: u64,
        title: &str,
    ) {
        view.update_in(cx, |v, window, cx| {
            v.panel_event(
                instance,
                PanelEvent::Context {
                    focus: None,
                    prompt: Some("Explain this".into()),
                    title: title.into(),
                    text: "Reference".into(),
                },
                window,
                cx,
            )
        });
    }

    #[gpui::test]
    fn split_chats_use_the_current_width_on_the_first_resize_frame(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let owner = harness.chat;
        let other = another_chat(&harness);
        let (view, cx) = open(&mut harness, &installed, cx);
        toggle(&view, cx);
        ready(&view, cx);
        split_with(&view, cx, other);
        view.update(cx, |v, cx| {
            for chat_id in [owner, other] {
                v.apply_conversation(
                    ConversationEvent::AssistantDelta {
                        chat_id,
                        message_id: Uuid::new_v4(),
                        delta: "A line of text that wraps as the window narrows. ".repeat(10),
                    },
                    cx,
                );
            }
            cx.notify();
        });
        cx.run_until_parked();
        for width in [1400., 1110., 910., 1260.] {
            cx.simulate_resize(gpui::size(px(width), px(800.)));
            // The test platform can settle a simulated resize synchronously. Change
            // the split inside the draw transaction to inspect its very first frame.
            cx.update(|window, cx| {
                view.update(cx, |v, _| {
                    let panes::Layout::Split(split) = v.panes.root() else {
                        panic!("missing split")
                    };
                    let (id, ratio) = (split.id, split.ratio);
                    assert!(v.panes.resize(id, if ratio < 0.5 { 0.55 } else { 0.45 }));
                });
                window.refresh();
                window.draw(cx).clear(cx);
                let v = view.read(cx);
                assert_eq!(v.panel.session.as_ref().unwrap().chat, owner);
                assert_eq!(v.active(), Some(other));
                for chat in [owner, other] {
                    let state = &v.states[&chat];
                    let viewport = state.list.viewport_bounds().size.width;
                    assert!(viewport > px(0.));
                    assert_eq!(
                        state.width,
                        (viewport - v.content_inset * 2.).clamp(px(1.), px(800.))
                    );
                    assert!(state.follow);
                }
            });
        }
        toggle(&view, cx);
    }

    #[gpui::test]
    fn focusing_another_visible_pane_keeps_the_panel_and_its_owner(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let owner = harness.chat;
        let other = another_chat(&harness);
        let (view, cx) = open(&mut harness, &installed, cx);
        toggle(&view, cx);
        ready(&view, cx);
        let instance = view.read_with(cx, |v, _| v.panel.session.as_ref().unwrap().instance);
        view.update(cx, |v, _| {
            v.browser.width = 444.;
            v.panel.session.as_mut().unwrap().model_view = true;
        });
        split_with(&view, cx, other);

        // Keys stay in the focused composer while the panel adds things to its own chat.
        view.update_in(cx, |v, window, cx| {
            v.states[&other].composer.focus_handle(cx).focus(window, cx);
        });
        attach(&view, cx, instance, "Part");
        view.update_in(cx, |v, window, cx| {
            v.panel_event(instance, PanelEvent::Draft("note".into()), window, cx);
            v.sync_browser(false, window, cx);
            v.sync_model_marks();
            let session = v.panel.session.as_ref().unwrap();
            assert_eq!((session.instance, session.chat), (instance, owner));
            assert_eq!(session.marks.as_deref(), Some(&[][..]));
            assert_eq!(v.browser.width, 444.);
            assert_eq!(v.active(), Some(other));
            assert_eq!(v.states[&owner].panel_context.len(), 1);
            assert!(v.states[&other].panel_context.is_empty());
            let owned = v.states[&owner].composer.read(cx).content();
            assert!(
                owned.contains("Explain this") && owned.contains("> note"),
                "{owned}"
            );
            assert_eq!(v.states[&other].composer.read(cx).content(), "");
            assert!(
                v.states[&other]
                    .composer
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(v.panel_name().unwrap().starts_with("Fixture $name · for "));
        });
        assert!(!installed.state.join("closed").exists());

        // Closing it from the other pane's menu is still an explicit close.
        toggle(&view, cx);
        view.read_with(cx, |v, _| assert!(!v.panel_is_open()));
        eventually("stdin to close", || installed.state.join("closed").exists());
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn removing_the_panels_chat_from_the_screen_closes_it(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let owner = harness.chat;
        let other = another_chat(&harness);
        let (view, cx) = open(&mut harness, &installed, cx);
        for how in ["tab", "pane", "replaced", "deleted"] {
            let chat = if how == "deleted" { other } else { owner };
            let kept = if how == "deleted" { owner } else { other };
            view.update(cx, |v, cx| {
                v.panes = panes::Panes::new(None);
                v.open_chat(chat, None, cx);
            });
            wait(&view, cx, |v| v.states.get(&chat).is_some_and(|s| s.loaded));
            view.update(cx, |v, _| {
                let project = v.projects[0].id.to_string();
                v.states.get_mut(&chat).unwrap().preferences.project_id = Some(project);
            });
            toggle(&view, cx);
            ready(&view, cx);
            let instance = view.read_with(cx, |v, _| v.panel.session.as_ref().unwrap().instance);
            split_with(&view, cx, kept);
            view.update_in(cx, |v, window, cx| {
                let pane = v.panes.pane_of(chat).unwrap();
                match how {
                    "tab" => v.close_tab(chat, cx),
                    "pane" => v.close_pane(pane, cx),
                    "replaced" => {
                        v.panes.focus(pane);
                        v.new_chat(cx);
                    }
                    _ => v.apply_event(UiEvent::Deleted(chat), cx),
                }
                v.sync_browser(false, window, cx);
                assert!(!v.panel_is_open(), "{how}");
            });
            // A late event reaches neither the chat that left nor the one that stayed.
            attach(&view, cx, instance, "Late");
            view.read_with(cx, |v, _| {
                assert!(
                    v.states.values().all(|s| s.panel_context.is_empty()),
                    "{how}"
                );
            });
        }
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn a_draft_keeps_its_panel_through_first_send_in_a_split(cx: &mut TestAppContext) {
        use smaller_talk_application::WorkspaceWrites;
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let other = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);
        let project = view.read_with(cx, |v, _| v.projects[0].clone());
        harness
            .runtime
            .block_on(harness.store.save_project(&project))
            .unwrap();
        let chat = view.update(cx, |v, cx| {
            v.new_chat_in_project(project.id, cx);
            v.active().unwrap()
        });
        toggle(&view, cx);
        ready(&view, cx);
        let instance = view.read_with(cx, |v, _| v.panel.session.as_ref().unwrap().instance);
        split_with(&view, cx, other);
        attach(&view, cx, instance, "Part");
        view.update(cx, |v, cx| {
            let settings = &mut v.states.get_mut(&chat).unwrap().preferences.execution;
            settings.model = Some("fixture".into());
            v.provider_status
                .insert(settings.provider, ProviderReadiness::Ready);
            v.send(chat, cx);
        });
        wait(&view, cx, |v| !v.states[&chat].enqueue_pending);
        view.read_with(cx, |v, _| {
            assert!(!v.is_new_chat(chat), "{:?}", v.states[&chat].error);
            assert_eq!(v.active(), Some(other));
            let session = v.panel.session.as_ref().unwrap();
            assert_eq!((session.instance, session.chat), (instance, chat));
        });
        attach(&view, cx, instance, "After send");
        view.read_with(cx, |v, _| {
            assert_eq!(v.states[&chat].panel_context.len(), 1);
            assert!(v.states[&other].panel_context.is_empty());
        });
        harness.chat = chat;
        assert_eq!(harness.sent().len(), 1);
        toggle(&view, cx);
    }

    #[gpui::test]
    fn draft_context_pills_wrap_at_their_own_width_and_remove_one(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);
        view.update(cx, |v, cx| {
            let text = "Side-Guide-Drawer.stl · Draft. Read the local model context at \"History/Selections/abcdef1234567890abcdef12.json\" and follow its guide.\nComment: Keep the four round details.";
            assert!(v.attach_draft_context(chat, "Model View".into(), "Drawer".into(), text.into(), cx));
        });
        cx.run_until_parked();
        let area = cx.debug_bounds("context-pills").unwrap();
        assert!(area.size.height >= gpui::px(22.), "single pill: {area:?}");
        view.update(cx, |v, cx| {
            for n in 1..10 {
                let text = format!(
                    "Mount · v2 · bushing · face-{n}. Read the local model context at \"History/Selections/{n:024x}.json\" and follow its guide.\nComment: A long comment that the pill leaves for hovering, number {n}."
                );
                assert!(v.attach_draft_context(chat, "Model View".into(), format!("{n}"), text, cx));
            }
        });
        for width in [900., 420.] {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(800.)));
            cx.run_until_parked();
            let ids: Vec<String> = view.read_with(cx, |v, _| {
                v.states[&chat]
                    .panel_context
                    .iter()
                    .map(|i| i.id.clone())
                    .collect()
            });
            let area = cx.debug_bounds("context-pills").unwrap();
            let bounds: Vec<_> = ids
                .iter()
                .map(|id| {
                    let selector: &'static str = format!("context-pill-{id}").leak();
                    cx.debug_bounds(selector).unwrap()
                })
                .collect();
            assert!(area.size.height <= gpui::px(118.), "{width}: {area:?}");
            assert!(
                bounds.iter().all(|b| b.size.width < gpui::px(290.)
                    && b.left() >= area.left()
                    && b.right() <= area.right()),
                "{width}: {area:?} {bounds:?}"
            );
            // With room, neighbours share a row. Either way the rest wrap below.
            if width > 600. {
                assert_eq!(bounds[0].top(), bounds[1].top(), "{width}");
            }
            assert!(bounds[9].top() > bounds[0].top(), "{width}");
        }
        let first = view.read_with(cx, |v, _| v.states[&chat].panel_context[0].id.clone());
        click(format!("remove-context-{first}").leak(), cx);
        view.read_with(cx, |v, _| {
            assert_eq!(v.states[&chat].panel_context.len(), 9);
            assert!(v.states[&chat].panel_context.iter().all(|i| i.id != first));
        });
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn closing_a_panel_never_leaves_its_address_for_the_browser(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let (view, cx) = open(&mut harness, &installed, cx);
        for how in 0..2 {
            toggle(&view, cx);
            ready(&view, cx);
            view.update_in(cx, |v, window, cx| {
                v.browser.remember_address("http://127.0.0.1:9/");
                // The browser cannot open while the panel owns the pane.
                v.open_browser(window, cx);
                assert!(v.panel_is_open());
                if how == 0 {
                    v.close_panel(window, cx, Some("gone".into()));
                } else {
                    v.close_browser(window, cx);
                }
                assert!(!v.panel_is_open());
                assert_eq!(v.browser.address(), "");
            });
        }
    }

    #[gpui::test]
    fn project_only_panel_opens_before_send_and_discards_safely(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let saved = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);
        let chat = view.update(cx, |v, cx| {
            v.new_chat_in_project(v.projects[0].id, cx);
            v.active().unwrap()
        });
        toggle(&view, cx);
        ready(&view, cx);
        let received = installed.state.join("received.jsonl");
        eventually("project open", || {
            std::fs::read_to_string(&received).is_ok_and(|s| s.contains('\n'))
        });
        let line = std::fs::read_to_string(received).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(line.lines().next().unwrap()).unwrap(),
            serde_json::json!({"type":"open","protocol":1,"project":installed.project})
        );
        view.update_in(cx, |v, window, cx| {
            let instance = v.panel.session.as_ref().unwrap().instance;
            let context = || PanelEvent::Context {
                focus: None,
                prompt: None,
                title: "Part".into(),
                text: "Reference".into(),
            };
            v.panel_event(instance, context(), window, cx);
            assert_eq!(
                v.session
                    .new_chat
                    .as_ref()
                    .unwrap()
                    .draft
                    .panel_context
                    .len(),
                1
            );
            v.open_chat(saved, None, cx);
            v.panel_event(instance, context(), window, cx);
            assert!(v.states[&saved].panel_context.is_empty());
            v.discard_new_chat(chat, cx);
            v.new_chat_in_project(v.projects[0].id, cx);
            let next = v.active().unwrap();
            assert_ne!(next, chat);
            v.panel_event(instance, context(), window, cx);
            assert!(v.states[&next].panel_context.is_empty());
        });
        assert!(harness.sent().is_empty());
    }

    #[gpui::test]
    fn opted_in_panel_keeps_identity_and_sends_context_once(cx: &mut TestAppContext) {
        use smaller_talk_application::WorkspaceWrites;
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let (view, cx) = open(&mut harness, &installed, cx);
        let project = view.read_with(cx, |v, _| v.projects[0].clone());
        harness
            .runtime
            .block_on(harness.store.save_project(&project))
            .unwrap();
        let chat = view.update(cx, |v, cx| {
            v.panel.installed[0].include_chat_id = true;
            v.new_chat_in_project(project.id, cx);
            v.active().unwrap()
        });
        toggle(&view, cx);
        ready(&view, cx);
        let received = installed.state.join("received.jsonl");
        eventually("draft open", || {
            std::fs::read_to_string(&received).is_ok_and(|s| s.contains('\n'))
        });
        let line = std::fs::read_to_string(received).unwrap();
        let open: serde_json::Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
        assert_eq!(open["chat"], chat.to_string());
        assert!(open.get("threads").is_none());
        view.update_in(cx, |v, window, cx| {
            let instance = v.panel.session.as_ref().unwrap().instance;
            v.panel_event(
                instance,
                PanelEvent::Context {
                    focus: None,
                    prompt: None,
                    title: "Part".into(),
                    text: "Reference".into(),
                },
                window,
                cx,
            );
            let settings = &mut v.states.get_mut(&chat).unwrap().preferences.execution;
            settings.model = Some("fixture".into());
            v.provider_status
                .insert(settings.provider, ProviderReadiness::Ready);
            v.send(chat, cx);
            let pending = v.session.new_chat.as_ref().unwrap();
            assert!(pending.submitted.is_some());
            assert_eq!(pending.remaining_draft(), Draft::default());
        });
        wait(&view, cx, |v| !v.states[&chat].enqueue_pending);
        view.read_with(cx, |v, _| {
            assert!(!v.is_new_chat(chat), "{:?}", v.states[&chat].error);
            assert_eq!(v.panel.session.as_ref().unwrap().chat, chat);
            assert!(v.states[&chat].panel_context.is_empty());
        });
        harness.chat = chat;
        assert_eq!(
            harness.sent(),
            ["Text from Fixture \\$name (local panel):\n> Reference"]
        );
        toggle(&view, cx);
    }

    #[gpui::test]
    fn a_panel_needs_a_chat_in_a_project_and_only_one_opens(cx: &mut TestAppContext) {
        let installed = Installed::new("normal");
        let mut harness = Harness::new();
        let chat = harness.chat;
        let (view, cx) = open(&mut harness, &installed, cx);

        // Without a project, or with a missing folder, nothing starts.
        view.update(cx, |v, _| {
            v.states.get_mut(&chat).unwrap().preferences.project_id = None
        });
        toggle(&view, cx);
        view.read_with(cx, |v, _| {
            assert!(!v.panel_is_open());
            assert!(v.banner.as_deref().unwrap().contains("project"));
        });
        view.update(cx, |v, _| {
            v.banner = None;
            let id = v.projects[0].id;
            v.projects[0].folder = Some(Path::new("/nonexistent/folder").into());
            v.states.get_mut(&chat).unwrap().preferences.project_id = Some(id.to_string());
        });
        toggle(&view, cx);
        view.read_with(cx, |v, _| {
            assert!(!v.panel_is_open());
            assert!(v.banner.as_deref().unwrap().contains("no folder"));
        });
        assert!(!installed.state.join("pid").exists());

        // A second program is not started beside the first, and toggling closes it.
        view.update(cx, |v, _| {
            v.banner = None;
            v.projects[0].folder = Some(installed.project.clone());
            v.panel = PanelUi::new(vec![
                installed.manifest(),
                PanelManifest {
                    id: "second".into(),
                    ..installed.manifest()
                },
            ]);
        });
        toggle(&view, cx);
        view.update_in(cx, |v, window, cx| v.toggle_panel("second", window, cx));
        view.read_with(cx, |v, _| {
            assert_eq!(v.panel.session.as_ref().unwrap().id, "fixture");
            assert!(
                v.banner
                    .as_deref()
                    .unwrap()
                    .contains("Close the open panel")
            );
        });
        toggle(&view, cx);
        view.read_with(cx, |v, _| assert!(!v.panel_is_open()));
    }

    #[gpui::test]
    fn a_panel_that_stops_or_fails_closes_with_a_message(cx: &mut TestAppContext) {
        for (mode, shown) in [
            ("exit_early", "exited before it was ready"),
            ("exit_ready", "the panel exited"),
            ("junk", "too many invalid lines"),
        ] {
            let installed = Installed::new(mode);
            let mut harness = Harness::new();
            let (view, cx) = open(&mut harness, &installed, cx);
            toggle(&view, cx);
            wait(&view, cx, |v| !v.panel_is_open());
            view.read_with(cx, |v, _| {
                let banner = v.banner.as_deref().unwrap();
                assert!(banner.starts_with("Fixture $name: "), "{banner}");
                assert!(banner.contains(shown), "{banner}");
            });
        }
    }

    #[test]
    fn the_menu_names_the_panel_it_would_open_or_close() {
        let manifest = PanelManifest {
            id: "p".into(),
            name: "Notes".into(),
            command: "/x".into(),
            include_chat_id: false,
            icon: Default::default(),
            args: vec![],
        };
        let ui = PanelUi::new(vec![manifest.clone()]);
        assert_eq!(ui.menu_label(&manifest), "Open Notes");
        assert!(PanelUi::new(vec![]).is_empty());
    }
}
