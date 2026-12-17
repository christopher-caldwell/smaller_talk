//! Only a user-initiated check can contact GitHub. Installation needs a second approval.
use anyhow::{Context, Result};
use gpui::{AnyWindowHandle, App, AsyncApp, PromptButton, PromptLevel};
use gpui_updater_core::{
    EngineConfig, GitHubSource, UpdateEngine, Verification, Version, VersionBinding,
};
use smaller_talk_speech::{Helper, RELEASE_KEY};
use std::{cell::Cell, rc::Rc};
use tokio::runtime::Handle;

pub fn packaged() -> bool {
    std::env::current_exe().is_ok_and(|path| path.ends_with("Contents/MacOS/Smaller Talk"))
}

fn config(current: Version) -> EngineConfig {
    EngineConfig::new(current)
        .minisign_public_key(RELEASE_KEY.trim())
        .verification(Verification::Signature)
        .version_binding(VersionBinding::Required)
        .max_download_size(256 * 1024 * 1024)
}

pub fn register(cx: &mut App, helper: Helper, runtime: Handle) {
    if !packaged() {
        return;
    }
    let busy = Rc::new(Cell::new(false));
    cx.on_action(move |_: &crate::CheckForUpdates, cx| {
        let Some(window) = cx.active_window() else {
            return;
        };
        if busy.replace(true) {
            return;
        }
        let (busy, helper, runtime) = (busy.clone(), helper.clone(), runtime.clone());
        cx.spawn(async move |cx| {
            let result = check(window, cx, runtime, helper).await;
            busy.set(false);
            if let Err(error) = result {
                let _ = window.update(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Critical,
                        "Couldn’t update Smaller Talk",
                        Some(&format!("{error:#}")),
                        &["OK"],
                        cx,
                    )
                });
            }
        })
        .detach();
    });
}

async fn check(
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
    runtime: Handle,
    helper: Helper,
) -> Result<()> {
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let engine = UpdateEngine::new(
        GitHubSource::new("christopher-caldwell", "smaller_talk")
            .asset_contains("-macos-arm64.dmg")
            .with_minisig(),
        config(current.clone()),
    );
    let (release, engine) = runtime
        .spawn_blocking(move || (engine.check(), engine))
        .await?;
    let Some(release) = release? else {
        window
            .update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Info,
                    "Smaller Talk is up to date",
                    Some(&format!("You’re running {current}.")),
                    &["OK"],
                    cx,
                )
            })?
            .await
            .ok();
        return Ok(());
    };
    let notes = release
        .notes
        .as_deref()
        .unwrap_or_default()
        .chars()
        .take(700)
        .collect::<String>();
    let detail = format!(
        "You’re running {current}. Finish active tasks first. Smaller Talk will download and verify the update, then restart.\n\n{notes}"
    );
    let confirm = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Info,
            &format!("Smaller Talk {} is available", release.version),
            Some(&detail),
            &[
                PromptButton::cancel("Later"),
                PromptButton::ok("Install and Restart"),
            ],
            cx,
        )
    })?;
    if confirm.await != Ok(1) {
        return Ok(());
    }
    let update_speech = cx.update(|cx| cx.global::<crate::Root>().0.read(cx).read_aloud_enabled());
    let path = runtime
        .spawn_blocking(move || -> Result<_> {
            let artifact = engine.download(&release, |_, _| {})?;
            // Stage alongside the old engine so a failed app update leaves speech usable.
            if update_speech && helper.installed() {
                helper
                    .install(&release.version, &|_| {})
                    .map_err(anyhow::Error::msg)?;
            }
            engine
                .install(&artifact)?
                .restart_path
                .context("Reopen Smaller Talk to finish updating.")
        })
        .await??;
    cx.update(|cx| {
        cx.set_restart_path(path);
        cx.restart();
    });
    Ok(())
}
