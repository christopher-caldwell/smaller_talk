use super::*;
use crate::shell::run_blocks::tests::{Harness, wait};
use gpui::{TestAppContext, VisualTestContext};
use smaller_talk_infrastructure::HttpsFetch;

/// A panel-only package and a chat helper package, in folders with spaces.
fn package(root: &std::path::Path, name: &str, spec: serde_json::Value) -> PathBuf {
    let folder = root.join(format!("{name} source"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("run.py"), "").unwrap();
    let mut manifest = serde_json::json!({
        "schema": 1, "id": name, "name": name, "version": "1", "files": ["run.py"],
    });
    for (key, value) in spec.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    std::fs::write(folder.join("extension.json"), manifest.to_string()).unwrap();
    folder
}

fn panel_spec() -> serde_json::Value {
    serde_json::json!({"protocols": {"panel": 1},
        "panel": {"id": "notes", "name": "Notes", "command": "/bin/sh", "args": ["{package}/run.py"]}})
}

fn enable(
    harness: &Harness,
    view: &Entity<ChatsView>,
    data: &std::path::Path,
    cx: &mut VisualTestContext,
) -> Arc<Packages> {
    let packages = Arc::new(Packages::open(data).with_skill_locations(
        smaller_talk_infrastructure::SkillLocations {
            home: Some(data.join("home")),
            claude_config: None,
        },
    ));
    let admin = ExtensionAdmin {
        packages: packages.clone(),
        chats: harness.services.chats.clone(),
        store: harness.store.clone(),
        fetch: Arc::new(HttpsFetch),
        home: None,
        started: packages.records().0,
        problems: Default::default(),
        helper: None,
    };
    view.update(cx, |v, _| v.enable_extension_management(admin));
    packages
}

fn submit(view: &Entity<ChatsView>, chat: Uuid, text: &str, cx: &mut VisualTestContext) {
    let text = text.to_owned();
    view.update_in(cx, |v, window, cx| {
        v.states[&chat]
            .composer
            .update(cx, |e, cx| e.set_content(text, window, cx));
    });
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        v.popup = None;
        v.send(chat, cx)
    });
}

#[gpui::test]
fn a_local_package_is_reviewed_installed_and_uninstalled(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = package(&root, "notes", panel_spec());
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    let packages = enable(&harness, &view, &root.join("data"), cx);
    let text = |v: &ChatsView, cx: &gpui::App| v.states[&chat].composer.read(cx).content();

    // Cancelling keeps nothing.
    let command = format!("/extension install {}", source.display());
    submit(&view, chat, &command, cx);
    wait(&view, cx, |v| v.manage.dialog.is_some());
    view.update(cx, |v, cx| {
        assert_eq!(text(v, cx), "");
        v.close_extension_dialog(cx);
    });
    assert!(packages.records().0.is_empty());

    submit(&view, chat, &command, cx);
    wait(&view, cx, |v| v.manage.dialog.is_some());
    view.update(cx, |v, cx| v.install_reviewed_extension(cx));
    assert_eq!(packages.launches().panels[0].id, "notes");

    view.update(cx, |v, cx| v.close_extension_dialog(cx));
    submit(&view, chat, "/extension uninstall notes", cx);
    wait(&view, cx, |v| v.manage.dialog.is_some());
    assert!(packages.record("notes").unwrap().files.is_some());
    view.update(cx, |v, cx| v.apply_extension_change(cx));
    assert!(packages.record("notes").unwrap().files.is_none());
}

#[gpui::test]
fn mixed_input_and_unusable_commands_keep_the_draft(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    enable(&harness, &view, temp.path(), cx);
    view.update(cx, |v, cx| {
        v.attach_draft_context(chat, "Panel".into(), "Item".into(), "text".into(), cx);
    });
    for command in [
        "/extension list",
        "/extension install https://github.com/o/r",
    ] {
        submit(&view, chat, command, cx);
        view.update(cx, |v, cx| {
            let state = &v.states[&chat];
            assert!(state.error.as_ref().unwrap().contains("alone"));
            assert_eq!(state.composer.read(cx).content(), command);
            assert_eq!(state.panel_context.len(), 1);
            assert!(v.manage.dialog.is_none() && !v.manage.busy);
        });
    }
    view.update(cx, |v, _| {
        v.states.get_mut(&chat).unwrap().panel_context.clear()
    });
    submit(&view, chat, "/extension uninstall nothing", cx);
    view.update(cx, |v, cx| {
        assert!(v.states[&chat].error.is_some());
        assert!(!v.states[&chat].composer.read(cx).content().is_empty());
    });
}

#[gpui::test]
fn a_chat_helper_binds_to_the_chat_it_was_installed_from(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = package(
        &root,
        "helper",
        serde_json::json!({"protocols": {"chat": 1},
            "chat": {"id": "helper", "command": "/bin/sh", "args": ["{package}/run.py", "{chat}"]}}),
    );
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    let packages = enable(&harness, &view, &root.join("data"), cx);
    submit(
        &view,
        chat,
        &format!("/extension install {}", source.display()),
        cx,
    );
    wait(&view, cx, |v| v.manage.dialog.is_some());
    view.update(cx, |v, cx| v.install_reviewed_extension(cx));
    let (_, config) = packages.launches().chat.unwrap();
    assert_eq!(config.chat, chat);
    assert_eq!(config.args[1], chat.to_string());
}

#[gpui::test]
fn a_new_inbox_is_saved_only_on_confirmation(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = package(
        &root,
        "helper",
        serde_json::json!({"protocols": {"chat": 1},
            "chat": {"id": "helper", "command": "/bin/sh", "args": ["{package}/run.py", "{chat}"]}}),
    );
    let mut harness = Harness::new();

    let (view, cx) = harness.open("First", cx);
    let chat = view.update(cx, |v, cx| {
        v.new_chat(cx);
        v.active().unwrap()
    });
    cx.run_until_parked();
    let packages = enable(&harness, &view, &root.join("data"), cx);
    submit(
        &view,
        chat,
        &format!("/extension install {}", source.display()),
        cx,
    );
    wait(&view, cx, |v| v.manage.dialog.is_some());
    view.update(cx, |v, cx| {
        assert!(v.is_new_chat(chat));
        v.install_reviewed_extension(cx)
    });
    wait(&view, cx, |v| !v.manage.busy && !v.is_new_chat(chat));
    let (_, config) = packages.launches().chat.unwrap();
    assert_eq!(config.chat, chat);
    assert_eq!(config.args[1], chat.to_string());
}

#[gpui::test]
fn completion_offers_commands_and_leaves_finished_ones_to_enter(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    enable(&harness, &view, temp.path(), cx);
    let mut offered = |typed: &str| {
        let text = typed.to_owned();
        view.update_in(cx, |v, window, cx| {
            v.popup = None;
            v.command_dismissed = None;
            v.states[&chat]
                .composer
                .update(cx, |e, cx| e.set_content(text, window, cx));
        });
        cx.run_until_parked();
        view.update(cx, |v, _| {
            matches!(v.popup, Some(Popup::Commands)).then(|| {
                v.picker_choices()
                    .into_iter()
                    .map(|c| match c.action {
                        PickerAction::Command(text) => text,
                        _ => unreachable!(),
                    })
                    .collect::<Vec<_>>()
            })
        })
    };
    assert_eq!(offered("/us"), Some(vec!["/usage".into()]));
    assert_eq!(offered("/ext"), Some(vec!["/extension ".into()]));
    assert_eq!(
        offered("/extension un"),
        Some(vec!["/extension uninstall ".into()])
    );
    for finished in [
        "/extension",
        "/extension list",
        "/extension install",
        "/extension install /tmp/a b",
    ] {
        assert_eq!(offered(finished), None, "{finished}");
    }
}

#[gpui::test]
fn removing_a_helper_keeps_its_timeline_read_only(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = package(
        &root,
        "helper",
        serde_json::json!({"protocols": {"chat": 1},
        "chat": {"id": "helper", "command": "/bin/sh", "args": ["{package}/run.py"]}}),
    );
    let mut harness = Harness::new();
    let chat = harness.chat;
    let data = root.join("data");
    let packages = Packages::open(&data);
    let staged = packages
        .stage(&PackageSource::Folder { path: source }, &HttpsFetch)
        .unwrap();
    let review = packages
        .review(
            &staged,
            Ok(ChatBinding {
                chat,
                chat_title: "First".into(),
                project_name: None,
                project: None,
            }),
        )
        .unwrap();
    packages
        .install(&staged, &review, review.settings.clone(), false)
        .unwrap();
    let binding = ExtensionBinding {
        id: "helper".into(),
        chat,
    };
    let question = IncomingRequest::new("q", RequestKind::Question, "Local", "Which?").unwrap();
    harness.runtime.block_on(async {
        harness
            .store
            .record_request(&binding, &question, chrono::Utc::now())
            .await
            .unwrap();
        harness
            .store
            .record_answer(&binding, "q", "staging", chrono::Utc::now())
            .await
            .unwrap();
    });
    packages.uninstall("helper").unwrap();

    let (view, cx) = harness.open("First", cx);
    enable(&harness, &view, &data, cx);
    wait(&view, cx, |v| v.states[&chat].extension_rows.len() == 2);
    view.update(cx, |v, _| {
        assert!(v.extension.is_none());
        assert_eq!(v.inactive_history[0].answer.as_deref(), Some("staging"));
        assert!(
            v.states[&chat]
                .extension_rows
                .iter()
                .all(|entry| entry.inactive)
        );
    });
}

#[gpui::test]
fn install_keeps_the_choice_and_actions_visible_when_details_are_open(cx: &mut TestAppContext) {
    use crate::shell::run_blocks::tests::click;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = package(
        &root,
        "notes",
        serde_json::json!({
            "settings": [
                {"name":"document","label":"Document","kind":"file"},
                {"name":"tool","label":"Program","kind":"executable","suggest":["/bin/sh"]}
            ],
            "protocols": {"panel":1},
            "panel":{"id":"notes","name":"Notes","command":"{setting:tool}",
                     "args":["{package}/run.py","{setting:document}"]}
        }),
    );
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    let packages = enable(&harness, &view, &root.join("data"), cx);
    submit(
        &view,
        chat,
        &format!("/extension install {}", source.display()),
        cx,
    );
    wait(&view, cx, |v| v.manage.dialog.is_some());
    cx.run_until_parked();
    assert!(cx.debug_bounds("extension-technical").is_none());
    click("extension-confirm", cx);
    assert!(packages.records().0.is_empty());
    let document = root.join("draft.txt");
    std::fs::write(&document, "Draft").unwrap();
    view.update(cx, |v, cx| {
        v.set_extension_setting("document".into(), document.clone(), cx)
    });
    cx.run_until_parked();
    click("extension-details", cx);
    assert!(cx.debug_bounds("extension-technical").is_some());
    cx.simulate_resize(gpui::size(px(480.), px(420.)));
    cx.run_until_parked();
    let confirm = cx.debug_bounds("extension-confirm").unwrap();
    assert!(confirm.bottom() <= px(420.));
    click("extension-confirm", cx);
    let record = packages.record("notes").unwrap();
    assert_eq!(record.settings["document"], document);
    assert_eq!(record.settings["tool"], PathBuf::from("/bin/sh"));
}

#[gpui::test]
fn no_setup_needed_when_the_only_file_is_optional(cx: &mut TestAppContext) {
    use crate::shell::run_blocks::tests::click;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut spec = panel_spec();
    spec["settings"] = serde_json::json!([{"name":"previous","label":"Previous setup","kind":"file","optional":true}]);
    let source = package(&root, "notes", spec);
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    let packages = enable(&harness, &view, &root.join("data"), cx);
    submit(
        &view,
        chat,
        &format!("/extension install {}", source.display()),
        cx,
    );
    wait(&view, cx, |v| v.manage.dialog.is_some());
    cx.run_until_parked();
    assert!(cx.debug_bounds("extension-technical").is_none());
    click("extension-confirm", cx);
    assert!(packages.record("notes").unwrap().settings.is_empty());
}

#[gpui::test]
fn detected_skills_can_be_declined_and_stay_declined_on_update(cx: &mut TestAppContext) {
    use crate::shell::run_blocks::tests::click;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut spec = panel_spec();
    spec["files"] = serde_json::json!(["run.py", "skills/notes/SKILL.md"]);
    let source = package(&root, "notes", spec);
    std::fs::create_dir_all(source.join("skills/notes")).unwrap();
    std::fs::write(
        source.join("skills/notes/SKILL.md"),
        "---\nname: notes\ndescription: Take notes\n---\nWrite notes.",
    )
    .unwrap();
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("First", cx);
    let packages = enable(&harness, &view, &root.join("data"), cx);
    view.update(cx, |v, _| {
        v.provider_status
            .insert(Provider::Codex, ProviderReadiness::Ready);
        v.provider_status
            .insert(Provider::Claude, ProviderReadiness::SignedOut);
    });
    submit(
        &view,
        chat,
        &format!("/extension install {}", source.display()),
        cx,
    );
    wait(&view, cx, |v| v.manage.dialog.is_some());
    cx.run_until_parked();
    click("skill-codex", cx);
    click("skill-claude", cx);
    click("extension-confirm", cx);
    assert!(packages.record("notes").unwrap().skills.unwrap().is_empty());
    view.update(cx, |v, cx| v.close_extension_dialog(cx));
    submit(&view, chat, "/extension update notes", cx);
    wait(&view, cx, |v| v.manage.dialog.is_some());
    cx.run_until_parked();
    click("skill-claude", cx);
    click("extension-confirm", cx);
    let skills = packages.record("notes").unwrap().skills.unwrap();
    assert_eq!(skills.len(), 1);
    assert!(skills[&Provider::Claude].is_symlink());
}
