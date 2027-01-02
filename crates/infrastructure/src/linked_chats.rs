//! The app-owned MCP server that offers the linked-chat and schedule tools to Claude and Codex.
//!
//! It is MCP's streamable HTTP transport on a loopback port chosen at first use, answered with
//! plain JSON (no event streams, no sessions). It is hand-written on Tokio rather than built on
//! an HTTP crate: the transport needs one POST route and a few JSON-RPC methods, and none of the
//! workspace's dependencies includes an HTTP server.
//!
//! Each chat gets its own random bearer token for this launch, and the token is the caller's
//! identity. Requests need that token, a loopback `Host`, and no `Origin`, so a web page cannot
//! reach the tools: it cannot set `Authorization` without a CORS preflight, which is never
//! answered.
mod http;
mod tools;

use async_trait::async_trait;
use smaller_talk_application::{
    ExecutionError, LinkedChatEndpoints, LinkedChatService, LinkedChatsEndpoint,
    ScheduleToolService,
};
use smaller_talk_domain::{ExecutionSettings, PermissionMode};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use uuid::Uuid;

/// The server's name in provider configuration. Claude names its tools after it.
pub(crate) const SERVER_NAME: &str = "smaller_talk_chats";
/// The environment variable Codex reads the bearer token from.
pub(crate) const TOKEN_VARIABLE: &str = "SMALLER_TALK_CHATS_TOKEN";

/// Whether a call to one of the app's tools is allowed without the provider asking the user.
/// Only `start_chat` asks, and only where the chat's permission mode asks for other actions. In
/// Plan mode the call is let through so the tool itself can refuse it with a reason. The
/// schedule tools that change anything ask the user themselves, in every mode, so the
/// provider's prompt would only be a second card.
pub(crate) fn auto_approves(tool: &str, settings: &ExecutionSettings) -> bool {
    tools::is_app_tool(tool)
        && (tool != "start_chat"
            || settings.plan_mode
            || matches!(
                settings.permission_mode(),
                PermissionMode::Auto | PermissionMode::FullAccess
            ))
}

/// The first of `smaller_talk_chats`, `smaller_talk_chats_2`, … that the user's own Claude and
/// Codex configuration does not already use, so that ours neither replaces nor hides theirs.
///
/// Settled once per workspace for the life of the app: a config edited mid-session must not
/// rename the server, or the tool names would change under a running conversation.
pub(crate) fn server_name(workspace: &Path) -> String {
    static NAMES: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    let mut names = NAMES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    names
        .entry(workspace.to_path_buf())
        .or_insert_with(|| read_server_name(workspace))
        .clone()
}

fn read_server_name(workspace: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".claude")));
    let codex = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".codex")));
    let files = [
        home.as_ref().map(|h| h.join(".claude.json")),
        claude.as_ref().map(|c| c.join(".claude.json")),
        claude.as_ref().map(|c| c.join("settings.json")),
        Some(workspace.join(".mcp.json")),
        Some(workspace.join(".claude/settings.json")),
        Some(workspace.join(".claude/settings.local.json")),
        codex.as_ref().map(|c| c.join("config.toml")),
        Some(workspace.join(".codex/config.toml")),
    ];
    let texts: Vec<String> = files
        .into_iter()
        .flatten()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect();
    pick_server_name(&texts)
}

pub(crate) fn pick_server_name(configs: &[String]) -> String {
    (1..)
        .map(|n| match n {
            1 => SERVER_NAME.to_owned(),
            n => format!("{SERVER_NAME}_{n}"),
        })
        .find(|name| {
            let quoted = format!("\"{name}\"");
            let table = format!("mcp_servers.{name}");
            !configs.iter().any(|text| {
                text.contains(&quoted)
                    || text.match_indices(&table).any(|(at, _)| {
                        matches!(
                            text[at + table.len()..].chars().next(),
                            None | Some(']' | '.' | ' ' | '=')
                        )
                    })
            })
        })
        .expect("an unused name exists")
}

/// The dedicated card's content when `tool` on `server` is the app's own `start_chat`.
pub(crate) fn start_chat_preview(
    server: &str,
    tool: &str,
    arguments: &serde_json::Value,
) -> Option<smaller_talk_domain::LinkedChatPreview> {
    if tool != "start_chat" {
        return None;
    }
    let text = |key: &str| {
        arguments[key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    Some(smaller_talk_domain::LinkedChatPreview {
        title: text("title").unwrap_or_default(),
        brief: text("brief").unwrap_or_default(),
        tool: tool.into(),
        server: server.into(),
        requested_provider: text("provider"),
        requested_model: text("model"),
        requested_effort: text("effort"),
        provider_label: None,
        model_label: None,
    })
}

#[derive(Default)]
struct Tokens {
    by_chat: HashMap<Uuid, String>,
    by_token: HashMap<String, Uuid>,
}

struct Inner {
    address: tokio::sync::OnceCell<SocketAddr>,
    tokens: Mutex<Tokens>,
    service: OnceLock<Arc<LinkedChatService>>,
    schedules: OnceLock<Arc<ScheduleToolService>>,
}

/// Offers the tools of an attached [`LinkedChatService`]; listens once the first chat asks.
#[derive(Clone)]
pub struct LinkedChatServer {
    inner: Arc<Inner>,
}

impl Default for LinkedChatServer {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkedChatServer {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                address: Default::default(),
                tokens: Default::default(),
                service: Default::default(),
                schedules: Default::default(),
            }),
        }
    }

    /// The service is built after the conversation service that needs this server.
    pub fn attach(&self, service: Arc<LinkedChatService>) {
        let _ = self.inner.service.set(service);
    }

    /// Offer the schedule tools too, while the Scheduled Tasks setting is on.
    pub fn attach_schedules(&self, service: Arc<ScheduleToolService>) {
        let _ = self.inner.schedules.set(service);
    }

    /// Bind the loopback listener if it is not bound yet.
    pub async fn address(&self) -> std::io::Result<SocketAddr> {
        let inner = self.inner.clone();
        self.inner
            .address
            .get_or_try_init(|| async move {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let address = listener.local_addr()?;
                tokio::spawn(http::serve(listener, inner));
                Ok(address)
            })
            .await
            .copied()
    }

    /// The chat's token for this launch, made on first use.
    pub fn token(&self, chat: Uuid) -> String {
        let mut tokens = self
            .inner
            .tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(token) = tokens.by_chat.get(&chat) {
            return token.clone();
        }
        // Two version-4 UUIDs: 244 bits from the operating system's random source.
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        tokens.by_chat.insert(chat, token.clone());
        tokens.by_token.insert(token.clone(), chat);
        token
    }
}

impl Inner {
    fn chat_for(&self, token: &str) -> Option<Uuid> {
        self.tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .by_token
            .get(token)
            .copied()
    }
}

#[async_trait]
impl LinkedChatEndpoints for LinkedChatServer {
    async fn endpoint(&self, chat: Uuid) -> Result<LinkedChatsEndpoint, ExecutionError> {
        let address = self.address().await.map_err(|error| {
            ExecutionError::with_source("Could not open the linked-chat tools", error)
        })?;
        Ok(LinkedChatsEndpoint {
            url: format!("http://{address}/mcp"),
            token: self.token(chat),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smaller_talk_domain::Provider;

    #[test]
    fn the_name_avoids_servers_the_user_configured() {
        assert_eq!(pick_server_name(&[]), SERVER_NAME);
        let workspace = tempfile::tempdir().unwrap();
        let first = server_name(workspace.path());
        std::fs::write(
            workspace.path().join(".mcp.json"),
            format!(r#"{{"mcpServers":{{"{first}":{{}}}}}}"#),
        )
        .unwrap();
        assert_eq!(server_name(workspace.path()), first, "kept for the launch");
        let claude = r#"{"mcpServers":{"smaller_talk_chats":{"type":"http"}}}"#.to_owned();
        assert_eq!(pick_server_name(&[claude]), "smaller_talk_chats_2");
        let codex = "[mcp_servers.smaller_talk_chats]\nurl = \"x\"\n[mcp_servers.smaller_talk_chats_2.env]\n".to_owned();
        assert_eq!(pick_server_name(&[codex]), "smaller_talk_chats_3");
        let similar = "[mcp_servers.smaller_talk_chats_extra]\n\"smaller_talk\"".to_owned();
        assert_eq!(pick_server_name(&[similar]), SERVER_NAME);
    }

    #[test]
    fn only_start_chat_follows_the_permission_mode() {
        let mut settings = ExecutionSettings {
            provider: Provider::Codex,
            ..Default::default()
        };
        for tool in [
            "send_message",
            "list_linked_chats",
            "read_linked_chat",
            "read_chat_history",
            "ask_chat",
        ] {
            assert!(auto_approves(tool, &settings));
        }
        for (mode, auto) in [
            (PermissionMode::ProviderDefault, false),
            (PermissionMode::Supervised, false),
            (PermissionMode::AcceptEdits, false),
            (PermissionMode::Auto, true),
            (PermissionMode::FullAccess, true),
        ] {
            settings.permissions.insert(Provider::Codex, mode);
            assert_eq!(auto_approves("start_chat", &settings), auto, "{mode:?}");
        }
        settings.permissions.clear();
        settings.plan_mode = true;
        assert!(auto_approves("start_chat", &settings));
        assert!(!auto_approves("unrecognized_tool", &settings));
    }

    #[tokio::test]
    async fn each_chat_keeps_one_token_for_the_launch() {
        let server = LinkedChatServer::new();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let first = server.endpoint(a).await.unwrap();
        assert_eq!(server.endpoint(a).await.unwrap(), first);
        let other = server.endpoint(b).await.unwrap();
        assert_ne!(other.token, first.token);
        assert_eq!(other.url, first.url);
        assert!(first.url.starts_with("http://127.0.0.1:"));
        assert_eq!(first.token.len(), 64);
        assert_eq!(server.inner.chat_for(&first.token), Some(a));
    }
}
