use crate::{
    ClaudeAdapter, CodexAdapter,
    claude::ClaudeCli,
    codex::CodexCli,
    gemini::GeminiCli,
    opencode::OpenCodeCli,
    provider::{Launch, NativeCli, Turn},
};
use async_trait::async_trait;
use smaller_talk_application::{
    ExecutionAdapter, ExecutionError, ExecutionEvent, ExecutionRequest, ProviderControl,
    ProviderUsage, SteerCommand,
};
use smaller_talk_domain::*;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    process::Command,
    sync::mpsc,
    time::{Instant, timeout},
};

#[derive(Clone)]
struct Connection {
    executable: PathBuf,
    enabled: bool,
    revision: u64,
    catalog: Option<(Instant, ProviderCapabilities)>,
}
pub struct AgentRouter {
    connections: Mutex<BTreeMap<Provider, Connection>>,
    skill_locations: Mutex<crate::SkillLocations>,
    codex: CodexCli,
    claude: ClaudeCli,
    opencode: OpenCodeCli,
    gemini: GeminiCli,
}
impl AgentRouter {
    /// Each chat whose parked Claude process started a reply by itself when background work
    /// ended. The first call takes the stream; later calls get `None`.
    pub fn background_follow_ups(
        &self,
    ) -> Option<tokio::sync::mpsc::UnboundedReceiver<uuid::Uuid>> {
        self.claude.sessions.follow_ups()
    }

    /// Ask every agent process to stop, with the commands it started. For quitting.
    pub fn stop_agent_processes(&self) {
        for provider in PROVIDERS {
            self.cli(provider).stop_all();
        }
    }

    pub fn new(codex: CodexAdapter, claude: ClaudeAdapter) -> Arc<Self> {
        Self::configured(|provider| match provider {
            Provider::Codex => (codex.executable().into(), true),
            Provider::Claude => (claude.executable().into(), true),
            // Off until configured, as for a new installation.
            Provider::OpenCode | Provider::Gemini => (provider.executable_name().into(), false),
        })
    }

    pub fn configured(config: impl Fn(Provider) -> (PathBuf, bool)) -> Arc<Self> {
        let connections = PROVIDERS.map(|provider| {
            let (executable, enabled) = config(provider);
            (
                provider,
                Connection {
                    executable,
                    enabled,
                    revision: 0,
                    catalog: None,
                },
            )
        });
        Arc::new(Self {
            skill_locations: Mutex::new(crate::SkillLocations::default()),
            codex: CodexCli::default(),
            claude: ClaudeCli::default(),
            opencode: OpenCodeCli::default(),
            gemini: GeminiCli::default(),
            connections: Mutex::new(connections.into()),
        })
    }
    /// Where each provider's implementation is registered.
    pub(crate) fn cli(&self, provider: Provider) -> &dyn NativeCli {
        match provider {
            Provider::Codex => &self.codex,
            Provider::Claude => &self.claude,
            Provider::OpenCode => &self.opencode,
            Provider::Gemini => &self.gemini,
        }
    }
    pub(crate) fn launch(&self, provider: Provider) -> Result<Launch, ExecutionError> {
        let connection = self.connection(provider)?;
        Ok(self.launch_for(connection))
    }
    fn launch_for(&self, connection: Connection) -> Launch {
        Launch {
            executable: connection.executable,
            revision: connection.revision,
            skill_locations: self.skill_locations(),
        }
    }
    pub fn configure_skill_locations(&self, locations: crate::SkillLocations) {
        if let Ok(mut current) = self.skill_locations.lock() {
            *current = locations;
        }
    }
    pub(crate) fn skill_locations(&self) -> crate::SkillLocations {
        self.skill_locations
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default()
    }
    pub(crate) fn skill_revision(&self, provider: Provider) -> u64 {
        self.connections
            .lock()
            .map(|c| c[&provider].revision)
            .unwrap_or(u64::MAX)
    }
    fn connection(&self, provider: Provider) -> Result<Connection, ExecutionError> {
        let connection = self
            .connections
            .lock()
            .map_err(|_| ExecutionError::new("Provider configuration is unavailable"))?[&provider]
            .clone();
        if !connection.enabled {
            return Err(ExecutionError::new(format!(
                "{} is disabled. Enable it in Settings or select another provider; queued messages are preserved.",
                provider.label()
            )));
        }
        Ok(connection)
    }
    pub(crate) fn executable_for(&self, provider: Provider) -> Result<PathBuf, ExecutionError> {
        Ok(self.connection(provider)?.executable)
    }
    async fn catalog(
        &self,
        provider: Provider,
        refresh: bool,
        previous: Option<(u64, ProviderCapabilities)>,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        let mut connection = self.connection(provider)?;
        let cli = self.cli(provider);
        if !refresh
            && let Some((at, catalog)) = &connection.catalog
            && cli
                .catalog_lifetime()
                .is_none_or(|lifetime| at.elapsed() < lifetime)
        {
            return Ok(catalog.clone());
        }
        let connection_catalog = connection.catalog.take().map(|(_, catalog)| catalog);
        let launch = self.launch_for(connection);
        let revision = launch.revision;
        let catalog = cli.capabilities(launch).await?;
        let catalog = cli.merge_discovered_catalog(
            previous
                .as_ref()
                .filter(|(previous_revision, _)| *previous_revision == revision)
                .map(|(_, catalog)| catalog)
                .or(connection_catalog.as_ref()),
            catalog,
        );
        self.save_catalog(provider, revision, catalog, false)
    }

    fn save_catalog(
        &self,
        provider: Provider,
        revision: u64,
        catalog: ProviderCapabilities,
        from_turn: bool,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        let mut connections = self
            .connections
            .lock()
            .map_err(|_| ExecutionError::new("Provider configuration is unavailable"))?;
        let current = connections.get_mut(&provider).expect("known provider");
        if current.revision != revision {
            return Err(ExecutionError::new(
                "Provider configuration changed during discovery. Refresh to try again.",
            ));
        }
        let catalog = if from_turn {
            self.cli(provider)
                .merge_turn_catalog(current.catalog.as_ref().map(|(_, cached)| cached), catalog)
        } else {
            catalog
        };
        current.catalog = Some((Instant::now(), catalog.clone()));
        Ok(catalog)
    }
}
#[async_trait]
impl ProviderControl for AgentRouter {
    fn configure(&self, provider: Provider, executable: PathBuf, enabled: bool) {
        if let Ok(mut connections) = self.connections.lock() {
            let current = connections.get_mut(&provider).expect("known provider");
            if current.executable != executable || current.enabled != enabled {
                current.executable = executable;
                current.enabled = enabled;
                current.revision += 1;
                current.catalog = None;
            }
        }
    }
    async fn readiness(&self, provider: Provider) -> ProviderReadiness {
        let executable = match self.connections.lock() {
            Ok(c) => c[&provider].executable.clone(),
            Err(_) => {
                return ProviderReadiness::Unavailable(
                    "Provider configuration is unavailable".into(),
                );
            }
        };
        let cli = self.cli(provider);
        let mut command = Command::new(executable);
        command.args(cli.readiness_args()).kill_on_drop(true);
        match timeout(Duration::from_secs(8), command.output()).await {
            Ok(Ok(output)) => cli.readiness_from_output(&output),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => ProviderReadiness::Missing,
            Ok(Err(_)) => {
                ProviderReadiness::Unavailable("Could not run the configured executable".into())
            }
            Err(_) => ProviderReadiness::Unavailable("Provider status check timed out".into()),
        }
    }
    async fn refresh(&self, provider: Provider) -> Result<ProviderCapabilities, ExecutionError> {
        let previous = {
            let mut connections = self
                .connections
                .lock()
                .map_err(|_| ExecutionError::new("Provider configuration is unavailable"))?;
            let connection = connections.get_mut(&provider).expect("known provider");
            connection.revision += 1;
            connection
                .catalog
                .take()
                .map(|(_, catalog)| (connection.revision, catalog))
        };
        self.catalog(provider, true, previous).await
    }
}
#[async_trait]
impl ExecutionAdapter for AgentRouter {
    async fn usage(&self, provider: Provider) -> Result<ProviderUsage, ExecutionError> {
        self.cli(provider).usage(self.launch(provider)?).await
    }

    async fn compact(
        &self,
        request: smaller_talk_application::CompactionRequest,
    ) -> Result<smaller_talk_application::CompactionOutcome, ExecutionError> {
        let provider = request.settings.provider;
        let launch = self.launch(provider)?;
        self.cli(provider).compact(launch, request).await
    }

    async fn capabilities(
        &self,
        provider: Provider,
    ) -> Result<ProviderCapabilities, ExecutionError> {
        self.catalog(provider, false, None).await
    }
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        let (_, responses) = mpsc::unbounded_channel();
        self.execute_interactive(request, events, responses).await
    }
    async fn execute_controlled(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        responses: mpsc::UnboundedReceiver<InteractionResponse>,
        controls: mpsc::UnboundedReceiver<SteerCommand>,
    ) -> Result<(), ExecutionError> {
        let provider = request.settings.provider;
        let launch = self.launch(provider)?;
        let revision = launch.revision;
        let updates = events.clone();
        let catalog_updated = |catalog: ProviderCapabilities| {
            if let Ok(catalog) = self.save_catalog(provider, revision, catalog, true) {
                let _ = updates.send(ExecutionEvent::CatalogUpdated { catalog, revision });
            }
        };
        let turn = Turn {
            request,
            events,
            responses,
            controls,
        };
        self.cli(provider)
            .execute(launch, turn, &catalog_updated)
            .await
    }
    async fn execute_interactive(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
        responses: mpsc::UnboundedReceiver<InteractionResponse>,
    ) -> Result<(), ExecutionError> {
        let (_, controls) = mpsc::unbounded_channel();
        self.execute_controlled(request, events, responses, controls)
            .await
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn usage_routes_to_a_native_read_without_model_or_thread_selection() {
    use smaller_talk_application::ProviderUsage;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let fixture = |name: &str, script: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    };
    let gemini = fixture(
        "agy",
        r#"#!/bin/sh
[ "$#" = 2 ] && [ "$1" = usage ] && [ "$2" = --json ] || exit 1
cat <<'JSON'
{"status":"SUCCESS","num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"name":"Shared quota","window":"weekly","remaining_fraction":0.65},{"name":"Unrelated model"}]}]}}}
JSON
"#,
    );
    let opencode = fixture(
        "opencode",
        r#"#!/bin/sh
[ "$#" = 4 ] && [ "$1" = stats ] && [ "$2" = --days ] && [ "$3" = 7 ] && [ "$4" = --json ] || exit 1
cat <<'JSON'
{"sessions":2,"tokens":{"input":7,"output":3},"cost":0.04}
JSON
"#,
    );
    let codex = fixture(
        "codex",
        r#"#!/usr/bin/env python3
import json, sys
assert sys.argv[1:] == ["app-server", "--stdio"]
req = json.loads(sys.stdin.readline())
assert req["method"] == "initialize"
print(json.dumps({"id": req["id"], "result": {}}), flush=True)
assert json.loads(sys.stdin.readline())["method"] == "initialized"
req = json.loads(sys.stdin.readline())
assert req["method"] == "account/rateLimits/read"
limits = {"codex": {"limitName": "Codex", "primary": {"windowDurationMins": 300, "usedPercent": 25}}}
print(json.dumps({"id": req["id"], "result": {"rateLimitsByLimitId": limits}}), flush=True)
assert sys.stdin.read() == ""
"#,
    );
    let claude = fixture(
        "claude",
        r#"#!/usr/bin/env python3
import json, sys
assert "--no-session-persistence" in sys.argv
req = json.loads(sys.stdin.readline())
assert req["request"]["subtype"] == "initialize"
supported = not sys.argv[0].endswith("-shadowed")
print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": req["request_id"], "response": {"commands": [{"name": "usage", "builtin": supported}]}}}), flush=True)
if supported:
    req = json.loads(sys.stdin.readline())
    assert req["message"]["content"] == "/usage"
    print(json.dumps({"type": "result", "local_command": "usage", "num_turns": 0, "is_error": False, "result": "Claude plan usage fixture"}), flush=True)
else:
    assert sys.stdin.read() == ""
"#,
    );
    let shadowed = dir.path().join("claude-shadowed");
    std::fs::copy(&claude, &shadowed).unwrap();
    let router = AgentRouter::configured(|provider| {
        let path = match provider {
            Provider::Gemini => gemini.clone(),
            Provider::OpenCode => opencode.clone(),
            Provider::Codex => codex.clone(),
            Provider::Claude => claude.clone(),
        };
        (path, true)
    });
    for (provider, expected) in [
        (
            Provider::Gemini,
            "Gemini Models · Shared quota (weekly) · 65% left",
        ),
        (
            Provider::OpenCode,
            "OpenCode local stats, last 7 days\n2 sessions · 7 input tokens · 3 output tokens · $0.04 recorded cost",
        ),
        (Provider::Codex, "Codex · 5h · 75% left"),
        (Provider::Claude, "Claude plan usage fixture"),
    ] {
        assert_eq!(
            router.usage(provider).await.unwrap(),
            ProviderUsage::Report(expected.into())
        );
    }
    router.configure(Provider::Claude, shadowed, true);
    assert!(matches!(
        router.usage(Provider::Claude).await.unwrap(),
        ProviderUsage::LastReported { .. }
    ));

    router.configure(Provider::Gemini, gemini, false);
    assert!(router.usage(Provider::Gemini).await.is_err());
    assert!(router.usage(Provider::OpenCode).await.is_ok());
}
