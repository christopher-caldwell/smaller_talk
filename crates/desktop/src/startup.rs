use anyhow::Context as _;
use smaller_talk_domain::{AppSettings, Provider};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub fn database_path() -> anyhow::Result<PathBuf> {
    if let Some(data_dir) = std::env::var_os("SMALLER_TALK_DATA_DIR") {
        return Ok(PathBuf::from(data_dir).join("chats.sqlite3"));
    }

    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/SmallerTalk/chats.sqlite3"))
}

/// The shell that commands run from a reply use.
pub fn login_shell() -> PathBuf {
    std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .map_or_else(|| PathBuf::from("/bin/zsh"), PathBuf::from)
}

/// Resolve user-controlled paths at the desktop composition boundary.
pub fn provider_config(provider: Provider, settings: &AppSettings) -> (PathBuf, bool) {
    let key = match provider {
        Provider::Codex => "SMALLER_TALK_CODEX_BIN",
        Provider::Claude => "SMALLER_TALK_CLAUDE_BIN",
    };
    let prefs = settings.provider(provider);
    let explicit = std::env::var_os(key)
        .map(PathBuf::from)
        .or_else(|| prefs.executable.clone());
    let path = resolve_executable(
        provider,
        explicit,
        std::env::var_os("PATH"),
        std::env::var_os("HOME"),
    );
    (path, prefs.enabled)
}

fn resolve_executable(
    provider: Provider,
    explicit: Option<PathBuf>,
    path: Option<OsString>,
    home: Option<OsString>,
) -> PathBuf {
    if let Some(path) = explicit {
        return path;
    }
    let name = provider.key();
    if let Some(path) = path
        && let Some(found) = std::env::split_paths(&path)
            .map(|p| p.join(name))
            .find(|p| is_executable_file(p))
    {
        return found;
    }
    if let Some(home) = home {
        let home = PathBuf::from(home);
        let local = home.join(".local/bin").join(name);
        if is_executable_file(&local) {
            return local;
        }
        if provider == Provider::Codex {
            for path in ["/opt/homebrew/bin/codex", "/usr/local/bin/codex"] {
                if is_executable_file(Path::new(path)) {
                    return path.into();
                }
            }
            if let Ok(entries) = std::fs::read_dir(home.join(".nvm/versions/node"))
                && let Some(path) = entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path().join("bin/codex"))
                    .filter(|path| is_executable_file(path))
                    .max()
            {
                return path;
            }
        }
    }
    name.into()
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

pub fn managed_claude_policy_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json"),
        PathBuf::from("/Library/Application Support/ClaudeCode/managed-mcp.json"),
        PathBuf::from("/etc/claude-code/managed-settings.json"),
        PathBuf::from("/etc/claude-code/managed-mcp.json"),
    ]
}

/// The panels the user installed in `panels/` of the data folder. Nothing is started; a manifest
/// that cannot be used is reported and left out.
pub fn installed_panels(data_dir: &Path) -> Vec<smaller_talk_infrastructure::PanelManifest> {
    let folder = data_dir.join("panels");
    let (panels, problems) = smaller_talk_infrastructure::discover_panels(&folder);
    for problem in problems {
        eprintln!("Panel not available: {problem}");
    }
    panels
}

/// Start the local extension the user configured, if any. The file is the only switch: with
/// no `chat-extension.json` in the data folder nothing is read, started or shown, and a file
/// that cannot be used is reported and ignored, so a typo cannot stop the app.
pub fn chat_extension(
    runtime: &tokio::runtime::Runtime,
    data_dir: &Path,
    store: std::sync::Arc<dyn smaller_talk_application::ExtensionStore>,
    chats: std::sync::Arc<smaller_talk_application::ChatService>,
    events: tokio::sync::mpsc::UnboundedSender<smaller_talk_application::ExtensionEvent>,
) -> Option<(
    std::sync::Arc<smaller_talk_application::ExtensionService>,
    smaller_talk_infrastructure::ExtensionSupervisor,
)> {
    use smaller_talk_application::{ExtensionBinding, ExtensionEvent, ExtensionService};
    use smaller_talk_infrastructure::{Backoff, ExtensionConfig, ExtensionSupervisor};
    use std::os::unix::fs::PermissionsExt;

    let file = data_dir.join("chat-extension.json");
    let usable = || -> Result<ExtensionConfig, String> {
        let config = ExtensionConfig::load(&file)?.ok_or_else(String::new)?;
        let executable = std::fs::metadata(&config.command)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        if !executable {
            return Err(format!(
                "{} is not an executable file",
                config.command.display()
            ));
        }
        match runtime.block_on(chats.find_chat(config.chat)) {
            Ok(Some(_)) => Ok(config),
            Ok(None) => Err("its chat does not exist".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    };
    let config = match usable() {
        Ok(config) => config,
        Err(why) if why.is_empty() => return None,
        Err(why) => {
            eprintln!("Chat extension not started ({}): {why}", file.display());
            return None;
        }
    };
    let service = std::sync::Arc::new(
        ExtensionService::new(
            store,
            ExtensionBinding {
                id: config.id.clone(),
                chat: config.chat,
            },
            events.clone(),
        )
        .paired_with(config.panel.clone())
        .share_thread_history(config.share_thread_history),
    );
    // Show what an earlier run saved before the extension says anything.
    let _ = events.send(ExtensionEvent::Requests(config.chat));
    let supervisor = ExtensionSupervisor::start(
        runtime.handle(),
        config,
        service.clone(),
        Backoff::default(),
    );
    Some((service, supervisor))
}

#[cfg(test)]
mod tests {
    #[test]
    fn explicit_executable_wins_over_path_search() {
        assert_eq!(
            super::resolve_executable(
                super::Provider::Codex,
                Some("/explicit/codex".into()),
                Some("/bin".into()),
                None
            ),
            std::path::PathBuf::from("/explicit/codex")
        );
    }
}
