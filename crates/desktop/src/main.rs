mod benchmark;
mod browser;
mod composer;
mod interactions;
mod markdown;
mod notes;
mod rich_text;
mod run;
mod selection;
#[cfg(target_os = "macos")]
mod setup;
mod shell;
mod startup;
mod theme;
mod transcript;
#[cfg(target_os = "macos")]
mod updates;

use anyhow::{Context as _, bail};
use gpui::{
    App, AppContext, Bounds, Global, KeyBinding, Menu, MenuItem, WindowBounds, WindowOptions,
    actions, px, size,
};
use smaller_talk_application::*;
use smaller_talk_database::{
    SqliteChangeFeed, SqliteChatStore, SqliteUnitOfWork, create_empty_database, migrate_existing,
    open_existing,
};
use smaller_talk_infrastructure::{AgentRouter, LocalAttachments};
use std::sync::Arc;
use tokio::runtime::Builder;

// Separate Rust's transient transcript allocations from long-lived AppKit
// allocations, and return freed pages without waiting for system pressure.
#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(target_os = "macos")]
fn reclaim_transcript_memory() -> std::time::Duration {
    let started = std::time::Instant::now();
    // SAFETY: mimalloc permits collection of the current thread's heap at any
    // time. It returns only unused pages and preserves all live allocations.
    unsafe { libmimalloc_sys::mi_collect(true) };
    started.elapsed()
}

/// A finished command's scrollback is a large, short-lived allocation.
fn command_runner(
    runtime: tokio::runtime::Handle,
) -> smaller_talk_infrastructure::PtyCommandRunner {
    let runner =
        smaller_talk_infrastructure::PtyCommandRunner::new(runtime, startup::login_shell());
    #[cfg(target_os = "macos")]
    let runner = runner.when_released(|| {
        reclaim_transcript_memory();
    });
    runner
}

actions!(
    smaller_talk,
    [
        Quit,
        CheckForUpdates,
        CloseTab,
        NewChat,
        NextTab,
        PreviousTab,
        SplitRight,
        SplitDown,
        NextPane,
        PreviousPane,
        ClosePane,
        ToggleSidebar,
        SearchChats,
        OpenSettings,
        ToggleBrowser
    ]
);
struct Root(gpui::Entity<shell::ChatsView>);

/// The app menu. The browser item exists only while its setting is on.
pub(crate) fn set_menus(cx: &mut App, browser: bool) {
    let mut items = vec![
        MenuItem::action("Settings…", OpenSettings),
        MenuItem::separator(),
        MenuItem::action("New Chat", NewChat),
        MenuItem::action("Search Chats", SearchChats),
        MenuItem::action("Toggle Sidebar", ToggleSidebar),
    ];
    #[cfg(target_os = "macos")]
    if updates::packaged() {
        items.insert(1, MenuItem::action("Check for Updates…", CheckForUpdates));
    }
    if browser {
        items.push(MenuItem::action("Toggle Browser", ToggleBrowser));
    }
    items.extend([
        MenuItem::action("Close Tab", CloseTab),
        MenuItem::separator(),
        MenuItem::action("Quit Smaller Talk", Quit),
    ]);
    let app = Menu {
        name: "Smaller Talk".into(),
        disabled: false,
        items,
    };
    // Native views use the macOS responder chain instead of GPUI's input bindings.
    #[cfg(target_os = "macos")]
    let menus = {
        use gpui::OsAction;
        use gpui_base::input::{Copy, Cut, Paste, SelectAll};

        let edit = Menu {
            name: "Edit".into(),
            disabled: false,
            items: vec![
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", Copy, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::separator(),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
            ],
        };
        vec![app, edit]
    };
    #[cfg(not(target_os = "macos"))]
    let menus = vec![app];
    cx.set_menus(menus);
}
impl Global for Root {}

fn open_window(cx: &mut App) {
    let view = cx.global::<Root>().0.clone();
    view.update(cx, |view, _| view.focus_composer = true);
    let bounds = Bounds::centered(None, size(px(1120.), px(780.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(480.), px(480.))),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Smaller Talk");
            cx.new(|cx| gpui_base::Root::new(view, window, cx))
        },
    )
    .expect("could not open Smaller Talk");
    cx.activate(true);
}

fn main() -> anyhow::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next();
    let benchmark = if command.as_deref() == Some("benchmark") {
        let directory = arguments
            .next()
            .context("benchmark requires its run directory")?;
        if arguments.next().is_some() {
            bail!("unexpected benchmark argument");
        }
        Some(benchmark::Session::start(std::path::Path::new(&directory))?)
    } else {
        None
    };
    let path = startup::database_path()?;
    let runtime = Builder::new_multi_thread()
        // These tasks drive async I/O; blocking file work has its own pool.
        // Avoid an idle executor and allocator cache for every host CPU.
        .worker_threads(2)
        .enable_all()
        .build()
        .context("could not start the async runtime")?;
    if let Some(benchmark) = &benchmark {
        benchmark.log.emit(
            "runtime_config",
            serde_json::json!({"tokio_workers":runtime.metrics().num_workers()}),
        );
    }
    match command.as_deref() {
        Some("db-create") => {
            runtime.block_on(create_empty_database(&path))?;
            println!("Created {}", path.display());
            return Ok(());
        }
        Some("db-migrate") => {
            runtime.block_on(migrate_existing(&path))?;
            println!("Migrated {}", path.display());
            return Ok(());
        }
        Some("--help" | "-h") => {
            println!(
                "Smaller Talk\n\n  db-create   Create the local database\n  db-migrate  Apply schema migrations\n  (no args)   Open the app\n\nSMALLER_TALK_DATA_DIR, SMALLER_TALK_CODEX_BIN, SMALLER_TALK_CLAUDE_BIN override local paths."
            );
            return Ok(());
        }
        Some("benchmark") => {}
        Some(other) => bail!("unknown command {other:?}; use --help"),
        None => {}
    }
    let mut launch_folder = std::env::current_dir()?;
    #[cfg(target_os = "macos")]
    if command.is_none() {
        let executable = std::env::current_exe()?;
        if executable.ends_with("Contents/MacOS/Smaller Talk") {
            if !setup::ready(&runtime, &path, &executable)? {
                return Ok(());
            }
            // Finder starts apps in /. Never use the filesystem root as an agent workspace.
            if launch_folder == std::path::Path::new("/") {
                launch_folder = path.with_file_name("Workspace");
                std::fs::create_dir_all(&launch_folder)?;
            }
        }
    }
    let store = Arc::new(SqliteChatStore::new(
        runtime.block_on(open_existing(&path)).with_context(|| {
            format!(
                "Could not open {}. Run `just db-setup` first.",
                path.display()
            )
        })?,
    ));
    let chats =
        Arc::new(ChatService::new(store.clone(), store.clone()).with_setup_writes(store.clone()));
    let workspace = Arc::new(WorkspaceService::new(store.clone(), store.clone()));
    let initial_chats = runtime
        .block_on(chats.list_chats())
        .context("Could not load chats; run `just db-migrate`.")?;
    runtime
        .block_on(workspace.recover_interrupted_turns())
        .context("Could not recover interrupted turns; run `just db-migrate`.")?;
    let session = runtime
        .block_on(workspace.session())
        .context("Could not load the workspace; run `just db-migrate`.")?;
    let projects = runtime.block_on(workspace.list_projects())?;
    let settings = Arc::new(SettingsService::new(store.clone(), store.clone()));
    let instructions = Arc::new(InstructionService::new(
        store.clone(),
        store.clone(),
        store.clone(),
    ));
    let app_settings = runtime
        .block_on(settings.load())
        .context("Could not load settings; run `just db-migrate`.")?;
    let router =
        AgentRouter::configured(|provider| startup::provider_config(provider, &app_settings));
    let data_dir = path
        .parent()
        .context("database has no parent")?
        .to_path_buf();
    let helper = smaller_talk_speech::Helper::new(&data_dir);
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let downloads = home.as_ref().map(|h| h.join("Downloads"));
    let diagnostics_log = Arc::new(smaller_talk_infrastructure::LocalDiagnostics::new(
        smaller_talk_infrastructure::LocalDiagnosticsConfig {
            dir: data_dir.join("diagnostics"),
            bundle_dir: downloads
                .filter(|d| d.is_dir())
                .unwrap_or_else(|| data_dir.join("logs")),
            app_version: env!("CARGO_PKG_VERSION").into(),
            claude_home: std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(Into::into)
                .or_else(|| home.as_ref().map(|h| h.join(".claude"))),
            codex_home: std::env::var_os("CODEX_HOME")
                .map(Into::into)
                .or_else(|| home.as_ref().map(|h| h.join(".codex"))),
        },
        router.clone(),
    ));
    // Always on, release builds included: a failure is only explainable if it was recorded.
    install_diagnostic_log(diagnostics_log.clone());
    DiagnosticEvent::new("app", "started")
        .fact("version", env!("CARGO_PKG_VERSION"))
        .fact("debug_build", cfg!(debug_assertions))
        .record();
    let skill_locations = smaller_talk_infrastructure::SkillLocations {
        home,
        claude_config: std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from),
    };
    router.configure_skill_locations(skill_locations.clone());
    let skills = Arc::new(SkillService::new(router.clone()));
    // Offered to a turn only while Linked Chats or Scheduled Tasks is on; it listens once a
    // turn asks.
    let linked_server = smaller_talk_infrastructure::LinkedChatServer::new();
    let app_approvals = Arc::new(AppApprovals::default());
    // Removes copies no record points at, then reads what to start.
    let packages = Arc::new(
        smaller_talk_infrastructure::Packages::open(&data_dir)
            .with_skill_locations(skill_locations),
    );
    let mut managed = packages.launches();
    let started_records = packages.records().0;
    // A moved inbox must not silently grant the helper access to another project.
    if let Some((id, config)) = &managed.chat
        && let Some(record) = started_records.iter().find(|r| &r.id == id)
        && let Some(expected) = record.binding.as_ref().and_then(|b| b.project.as_ref())
    {
        let project = runtime
            .block_on(workspace.preferences(config.chat))
            .ok()
            .and_then(|prefs| prefs.project_id)
            .and_then(|id| projects.iter().find(|p| p.id.to_string() == id));
        if project.and_then(|p| p.folder.as_ref()) != Some(expected) {
            managed.problems.insert(id.clone(), "The inbox no longer belongs to the saved project folder. Check its project before reconnecting.".into());
            managed
                .panels
                .retain(|p| record.panel.as_ref() != Some(&p.id));
            managed.chat = None;
        }
    }
    // Off unless the user set one up by hand or installed one.
    let (extension_output, extension_events) = tokio::sync::mpsc::unbounded_channel();
    let (extension, helper_status) = startup::chat_extension(
        &runtime,
        &data_dir,
        managed.chat.take(),
        store.clone(),
        chats.clone(),
        extension_output,
    );
    let conversation = Arc::new(
        ConversationService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            router.clone(),
            launch_folder.clone(),
        )
        .with_workspace(store.clone(), store.clone())
        .with_accepted_input_writes(store.clone())
        .with_settings(store.clone())
        .with_instructions(instructions.clone(), store.clone())
        .with_extension(extension.as_ref().map(|(s, _)| s.clone()))
        .with_skills(skills.clone(), store.clone())
        .with_display(store.clone())
        .with_plans(store.clone())
        .with_delegations(store.clone())
        .with_linked_chats(Arc::new(linked_server.clone()))
        .with_app_approvals(app_approvals.clone()),
    );
    runtime.block_on(store.recover_queues())?;
    let (queue_output, coordinator_events) = tokio::sync::mpsc::unbounded_channel();
    let queue = runtime.block_on(async {
        QueueCoordinator::start(
            store.clone(),
            store.clone(),
            Arc::new(EnqueueService::<SqliteUnitOfWork>::new(
                store.clone(),
                store.clone(),
            )),
            conversation.clone(),
            queue_output,
        )
    });
    let (linked_output, linked_events) = tokio::sync::mpsc::unbounded_channel();
    let linked = Arc::new(LinkedChatService::new(
        LinkedChatPorts {
            chats: store.clone(),
            workspace: store.clone(),
            settings: store.clone(),
            queue_queries: store.clone(),
            store: store.clone(),
            conversation: conversation.clone(),
            queue: queue.clone(),
            approvals: app_approvals.clone(),
        },
        linked_output,
    ));
    linked_server.attach(linked.clone());
    // A parked Claude process that starts a reply by itself, when background work it started
    // ends, gets an entry in its chat's queue that shows that reply.
    if let Some(mut follow_ups) = router.background_follow_ups() {
        let follow_ups_service = BackgroundFollowUps::new(store.clone(), queue.clone());
        runtime.spawn(async move {
            while let Some(chat) = follow_ups.recv().await {
                follow_ups_service.deliver(chat).await;
            }
        });
    }
    let (schedule_output, schedule_events) = tokio::sync::mpsc::unbounded_channel();
    let scheduler = Arc::new(SchedulerService::new(
        SchedulerPorts {
            store: store.clone(),
            settings: store.clone(),
            workspace: store.clone(),
            chats: chats.clone(),
            queue: queue.clone(),
            clock: Arc::new(SystemClock),
            launch_folder: launch_folder.clone(),
        },
        schedule_output,
    ));
    linked_server.attach_schedules(Arc::new(ScheduleToolService::new(ScheduleToolPorts {
        scheduler: scheduler.clone(),
        settings: store.clone(),
        workspace: store.clone(),
        chats: store.clone(),
        conversation: conversation.clone(),
        approvals: app_approvals.clone(),
    })));
    runtime
        .block_on(scheduler.recover())
        .context("Could not recover scheduled runs; run `just db-migrate`.")?;
    let queue_events = runtime.block_on(async {
        let watched = watch_queue(coordinator_events, linked, scheduler.clone());
        scheduler.start();
        watched.events
    });
    // Reads the queue from startup, so enabling mobile access later misses nothing.
    let live = Arc::new(LiveMonitor::new(Some(app_approvals.clone())));
    let (queue_events, forwarding) = live.clone().tap(queue_events);
    runtime.spawn(forwarding);
    let attachment_storage: Arc<dyn AttachmentStorage> = Arc::new(LocalAttachments::new(
        path.parent()
            .context("database has no parent")?
            .canonicalize()?
            .join("attachments"),
    ));
    runtime.block_on(
        attachment_storage
            .collect_unreferenced(runtime.block_on(workspace.attachment_references())?),
    )?;
    // Phones the owner gives chat control act through the same services as this window.
    let (remote, remote_events) = RemoteControl::new(RemotePorts {
        chats: chats.clone(),
        workspace: workspace.clone(),
        conversation: conversation.clone(),
        queue: queue.clone(),
        queue_queries: store.clone(),
        settings: settings.clone(),
        providers: router.clone(),
        attachments: attachment_storage.clone(),
        approvals: app_approvals.clone(),
        live: live.clone(),
    });
    let mobile = Arc::new(
        smaller_talk_mobile::Mobile::new(
            data_dir.join("mobile"),
            Arc::new(MonitorService::new(
                store.clone(),
                store.clone(),
                store.clone(),
                Arc::new(SqliteChangeFeed::new(path.clone())),
                live,
            )),
        )
        .with_control(remote),
    );
    if app_settings.mobile_access_enabled {
        // A failure is shown on the settings page.
        let _ = runtime.block_on(mobile.start());
    }
    let generator: Arc<dyn TextGenerator> =
        Arc::new(smaller_talk_infrastructure::CliTextGenerator::new(
            router.clone(),
            data_dir.join("rewrite"),
            startup::managed_claude_policy_paths(),
        ));
    let rewriter = Arc::new(RewriteService::new(
        generator.clone(),
        store.clone(),
        store.clone(),
    ));
    let diagnostics = Arc::new(
        DiagnosticsService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            diagnostics_log,
            generator,
        )
        .with_app_context(store.clone(), store.clone()),
    );
    let mut managed_panels = std::mem::take(&mut managed.panels);
    let extension_admin = shell::ExtensionAdmin {
        packages,
        chats: chats.clone(),
        store: store.clone(),
        fetch: Arc::new(smaller_talk_infrastructure::HttpsFetch),
        home: std::env::var_os("HOME").map(Into::into),
        started: started_records,
        problems: managed.problems,
        helper: helper_status,
    };
    let services = shell::Services {
        diagnostics,
        plans: store.clone(),
        delegations: store.clone(),
        skills,
        skill_queries: store.clone(),
        display: store.clone(),
        rewriter,
        settings,
        instructions,
        providers: router.clone(),
        repositories: Arc::new(smaller_talk_infrastructure::GitRepositoryReader::new(
            "git".into(),
            "gh".into(),
        )),
        runner: Arc::new(command_runner(runtime.handle().clone())),
        launch_folder,
        chats,
        conversation,
        queue,
        workspace,
        attachments: attachment_storage,
        runtime: runtime.handle().clone(),
        links: store.clone(),
        scheduler,
        app_approvals: Some(app_approvals),
        extension: extension.as_ref().map(|(service, _)| service.clone()),
        panels: {
            let mut panels = startup::installed_panels(&data_dir);
            panels.append(&mut managed_panels);
            panels.truncate(32);
            panels
        },
        speech: shell::SpeechServices {
            models: Arc::new(smaller_talk_speech::SpeechPack::new(
                &data_dir,
                helper.clone(),
            )),
            engine: {
                let helper = helper.clone();
                let handle = runtime.handle().clone();
                Arc::new(move |sink| {
                    smaller_talk_speech::start_engine(helper.clone(), &handle, sink)
                })
            },
        },
    };
    let mobile_handle = runtime.handle().clone();
    let app = gpui_platform::application().with_assets(theme::Icons);
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_window(cx);
        } else {
            cx.activate(true);
        }
    });
    #[cfg(target_os = "macos")]
    let update_handle = runtime.handle().clone();
    app.run(move |cx: &mut App| {
        #[cfg(target_os = "macos")]
        updates::register(cx, helper, update_handle);
        gpui_base::init(cx);
        rich_text::bind_keys(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-w", CloseTab, None),
            KeyBinding::new("cmd-t", NewChat, None),
            KeyBinding::new("cmd-n", NewChat, None),
            KeyBinding::new("ctrl-tab", NextTab, None),
            KeyBinding::new("ctrl-shift-tab", PreviousTab, None),
            KeyBinding::new("cmd-d", SplitRight, None),
            KeyBinding::new("cmd-shift-d", SplitDown, None),
            KeyBinding::new("cmd-alt-]", NextPane, None),
            KeyBinding::new("cmd-alt-[", PreviousPane, None),
            KeyBinding::new("cmd-alt-w", ClosePane, None),
            KeyBinding::new("cmd-shift-bracketright", NextTab, None),
            KeyBinding::new("cmd-shift-bracketleft", PreviousTab, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-f", SearchChats, None),
            // Handled only while the browser setting is on.
            KeyBinding::new("cmd-shift-b", ToggleBrowser, None),
        ]);
        set_menus(
            cx,
            app_settings.browser_enabled && browser::host::supported(),
        );
        let view = cx.new(|cx| {
            shell::ChatsView::new(
                services,
                initial_chats,
                projects,
                session,
                app_settings,
                shell::ServiceEvents {
                    queue: queue_events,
                    linked: linked_events,
                    schedules: schedule_events,
                    extension: extension_events,
                },
                cx,
            )
        });
        view.update(cx, |view, cx| {
            view.enable_extension_management(extension_admin);
            view.enable_mobile(mobile.clone());
            view.watch_remote(remote_events, cx);
        });
        if let Some(benchmark) = benchmark {
            view.update(cx, |view, cx| view.attach_benchmark(benchmark, cx));
        }
        cx.set_global(Root(view));
        let root = cx.global::<Root>().0.clone();
        let quitting_router = router.clone();
        let mobile_runtime = mobile_handle.clone();
        let mut extension = extension.map(|(_, supervisor)| supervisor);
        cx.on_app_quit(move |cx| {
            // Closes the extension's stdin and waits briefly for it to exit.
            let stopping = extension.take();
            let mut panel = None;
            let closing = mobile.clone();
            let closed = mobile_runtime.spawn(async move { closing.stop().await });
            let receiver = root.update(cx, |view, cx| {
                // First, and at once: nothing else ends them with the app.
                view.kill_commands();
                quitting_router.stop_agent_processes();
                panel = view.take_panel_process();
                view.persist_all(cx)
            });
            async move {
                let _ = closed.await;
                let _ = receiver.await;
                if let Some(panel) = panel {
                    panel.stop().await;
                }
                if let Some(supervisor) = stopping {
                    supervisor.stop().await;
                }
            }
        })
        .detach();
        open_window(cx);
    });
    Ok(())
}
