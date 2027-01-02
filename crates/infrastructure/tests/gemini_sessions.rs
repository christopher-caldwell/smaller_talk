//! Antigravity ACP through the public router, with a scripted CLI in place of Google.
#![cfg(unix)]
use serde_json::Value;
use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::*;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc;

const FAKE: &str = include_str!("fixtures/gemini_agent.py");

struct Fixture {
    directory: tempfile::TempDir,
    router: Arc<AgentRouter>,
}

impl Fixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("agy");
        std::fs::write(&executable, FAKE).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let router = router(&executable);
        Self { directory, router }
    }

    fn request(&self, model: &str, prompt: &str) -> ExecutionRequest {
        request(self.directory.path(), model, prompt)
    }

    fn method(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.directory.path().join("rpc.log"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|frame| frame["method"] == name)
            .map(|frame| frame["params"].clone())
            .collect()
    }

    fn flag(&self, name: &str) {
        std::fs::write(self.directory.path().join(name), "").unwrap();
    }
}

fn router(executable: &Path) -> Arc<AgentRouter> {
    let router = AgentRouter::new(CodexAdapter::new("missing"), ClaudeAdapter::new("missing"));
    router.configure(Provider::Gemini, executable.to_owned(), true);
    router
}

fn request(workspace: &Path, model: &str, prompt: &str) -> ExecutionRequest {
    ExecutionRequest {
        chat_id: uuid::Uuid::new_v4(),
        workspace: workspace.canonicalize().unwrap(),
        settings: ExecutionSettings {
            provider: Provider::Gemini,
            model: Some(model.into()),
            ..Default::default()
        },
        binding: None,
        prompt: prompt.into(),
        attachments: vec![],
        prior_context: None,
        retry_inputs: vec![],
        skills: vec![],
        instructions: Default::default(),
        linked_chats: None,
        continuation: false,
    }
}

async fn run(
    router: &AgentRouter,
    request: ExecutionRequest,
) -> Result<Vec<ExecutionEvent>, ExecutionError> {
    let (events, mut updates) = mpsc::unbounded_channel();
    tokio::time::timeout(Duration::from_secs(20), router.execute(request, events))
        .await
        .unwrap()?;
    let mut seen = Vec::new();
    while let Ok(event) = updates.try_recv() {
        seen.push(event);
    }
    Ok(seen)
}

fn final_text(events: &[ExecutionEvent]) -> Option<&str> {
    events.iter().find_map(|event| match event {
        ExecutionEvent::FinalAnswerText(text) => Some(text.as_str()),
        _ => None,
    })
}

#[tokio::test]
async fn an_unavailable_default_does_not_break_an_unrelated_selected_model() {
    let fixture = Fixture::new();
    let caps = fixture.router.refresh(Provider::Gemini).await.unwrap();
    assert_eq!(
        caps.models
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["unavailable-default", "gemini-helium", "gemini-hydrogen"]
    );
    assert!(fixture.method("session/set_config_option").is_empty());
    assert!(fixture.method("session/prompt").is_empty());

    let chosen = fixture.request("gemini-hydrogen", "hello");
    let events = run(&fixture.router, chosen.clone()).await.unwrap();
    assert_eq!(final_text(&events), Some("using gemini-hydrogen"));
    let caps = fixture.router.capabilities(Provider::Gemini).await.unwrap();
    assert!(
        caps.models
            .iter()
            .any(|model| model.id == "unavailable-default" && model.is_default)
    );
    assert!(caps.models.iter().any(|model| model.id == "gemini-hydrogen" && model.efforts.contains(&"low".to_owned())));
    assert_eq!(
        fixture
            .method("session/set_config_option")
            .iter()
            .map(|args| args["value"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["gemini-hydrogen"]
    );

    let error = run(
        &fixture.router,
        fixture.request("disabled-model", "do not send"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("disabled-model"));
    fixture.flag("reject-gemini-helium");
    let error = run(
        &fixture.router,
        fixture.request("gemini-helium", "do not send"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("gemini-helium"));
    assert_eq!(fixture.method("session/prompt").len(), 1);

    assert_eq!(
        final_text(&run(&fixture.router, chosen).await.unwrap()),
        Some("using gemini-hydrogen")
    );
}

#[tokio::test]
async fn negotiated_options_set_the_requested_model_at_session_creation() {
    let fixture = Fixture::new();
    fixture.flag("session-options");
    fixture.router.refresh(Provider::Gemini).await.unwrap();
    assert_eq!(fixture.method("session/options").len(), 1);
    assert!(fixture.method("session/new").is_empty());
    let events = run(&fixture.router, fixture.request("gemini-helium", "hello"))
        .await
        .unwrap();
    assert_eq!(final_text(&events), Some("using gemini-helium"));
    assert_eq!(
        fixture.method("session/new")[0]["configOptions"][0]["value"],
        "gemini-helium"
    );
    assert!(fixture.method("session/set_config_option").is_empty());
}

#[tokio::test]
async fn catalog_auth_and_unconfirmed_selection_are_recoverable_without_sending() {
    let fixture = Fixture::new();
    fixture.flag("signed-out");
    let error = fixture.router.refresh(Provider::Gemini).await.unwrap_err();
    assert!(error.to_string().contains("Run agy"));
    std::fs::remove_file(fixture.directory.path().join("signed-out")).unwrap();
    fixture.router.refresh(Provider::Gemini).await.unwrap();
    fixture.flag("ignore-selection");
    let error = run(
        &fixture.router,
        fixture.request("gemini-helium", "do not send"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("did not confirm"));
    assert!(fixture.method("session/prompt").is_empty());
}

#[tokio::test]
async fn native_session_resumes_and_applies_plan_effort_instructions_and_mcp() {
    let fixture = Fixture::new();
    let mut request = fixture.request("gemini-helium", "hello");
    request.settings.effort = Some("high".into());
    request.settings.plan_mode = true;
    request.instructions.text = "Apply project instructions.".into();
    request.linked_chats = Some(LinkedChatsEndpoint {
        url: "http://127.0.0.1:3000/mcp".into(),
        token: "fixture-only".into(),
    });
    let events = run(&fixture.router, request.clone()).await.unwrap();
    let binding = events
        .into_iter()
        .find_map(|e| match e {
            ExecutionEvent::BindingEstablished(binding) => Some(binding),
            _ => None,
        })
        .unwrap();
    assert_eq!(binding.adapter_key, "gemini");
    assert_eq!(binding.native_session_id, "native-gemini");
    request.binding = Some(binding.clone());
    assert_eq!(
        final_text(&run(&fixture.router, request.clone()).await.unwrap()),
        Some("using gemini-helium")
    );
    let resumed = fixture.method("session/resume");
    assert_eq!(resumed[0]["sessionId"], "native-gemini");
    assert_eq!(
        fixture.method("session/new")[0]["_meta"]["antigravity"]["systemPrompt"]["append"],
        "Apply project instructions."
    );
    assert!(resumed[0]["_meta"]["antigravity"]["systemPrompt"].is_null());
    assert_eq!(
        resumed[0]["mcpServers"][0]["headers"][0]["value"],
        "Bearer fixture-only"
    );
    assert!(
        fixture
            .method("session/set_config_option")
            .iter()
            .any(|p| p["value"] == "plan")
    );
    assert!(
        fixture
            .method("session/set_config_option")
            .iter()
            .any(|p| p["value"] == "high")
    );

    let compaction = CompactionRequest {
        chat_id: request.chat_id,
        workspace: request.workspace,
        settings: request.settings,
        binding,
        instructions: request.instructions,
    };
    let outcome = fixture.router.compact(compaction.clone()).await.unwrap();
    assert_eq!(outcome, CompactionOutcome::Compacted);
    let native = fixture.method("headless/compact");
    assert_eq!(native[0]["session"], "native-gemini");
    assert_eq!(native[0]["model"], "gemini-helium");
    assert!(
        native[0]["args"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|pair| pair == ["--effort", "high"])
    );
    assert_eq!(
        fixture.method("session/prompt").len(),
        2,
        "no second ACP compaction"
    );

    fixture.flag("omit-checkpoint");
    let error = fixture
        .router
        .compact(compaction.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("did not confirm"));
    std::fs::remove_file(fixture.directory.path().join("omit-checkpoint")).unwrap();
    fixture.flag("wrong-checkpoint-session");
    let error = fixture.router.compact(compaction).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("checkpoint for a different session")
    );
}

#[tokio::test]
async fn permission_uses_the_id_of_the_offered_one_time_choice() {
    let fixture = Fixture::new();
    for (approved, expect) in [(true, "allow-this-request"), (false, "deny-this-request")] {
        let (events, mut updates) = mpsc::unbounded_channel();
        let (respond, responses) = mpsc::unbounded_channel();
        let router = fixture.router.clone();
        let request = fixture.request("gemini-helium", "permission");
        let task =
            tokio::spawn(
                async move { router.execute_interactive(request, events, responses).await },
            );
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = updates.recv().await {
                match event {
                    ExecutionEvent::Interaction(interaction) => {
                        respond
                            .send(InteractionResponse {
                                id: interaction.id,
                                approved,
                                ..Default::default()
                            })
                            .unwrap();
                    }
                    ExecutionEvent::FinalAnswerText(text) => {
                        assert_eq!(text, expect);
                        return;
                    }
                    _ => {}
                }
            }
            panic!("Gemini did not complete the turn");
        })
        .await
        .unwrap();
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn silent_denial_completes_as_a_permission_outcome() {
    let fixture = Fixture::new();
    let (events, mut updates) = mpsc::unbounded_channel();
    let (respond, responses) = mpsc::unbounded_channel();
    let router = fixture.router.clone();
    let request = fixture.request("gemini-helium", "deny silently");
    let task =
        tokio::spawn(async move { router.execute_interactive(request, events, responses).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut declined = false;
        while let Some(event) = updates.recv().await {
            match event {
                ExecutionEvent::Interaction(interaction) => {
                    respond
                        .send(InteractionResponse {
                            id: interaction.id,
                            ..Default::default()
                        })
                        .unwrap();
                }
                ExecutionEvent::PermissionDeclined => declined = true,
                ExecutionEvent::TextDelta(_) | ExecutionEvent::FinalAnswerText(_) => {
                    panic!("a provider denial must not fabricate assistant text");
                }
                _ => {}
            }
        }
        assert!(declined);
    })
    .await
    .unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn dropping_the_turn_cancels_its_native_session() {
    let fixture = Fixture::new();
    let request = fixture.request("gemini-helium", "cancel");
    let router = fixture.router.clone();
    let (events, mut updates) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move { router.execute(request, events).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(ExecutionEvent::TextDelta(text)) = updates.recv().await
                && text == "partial"
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    task.abort();
    let _ = task.await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while fixture.method("session/cancel").is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fixture.method("session/cancel")[0]["sessionId"],
        "native-gemini"
    );
}

#[tokio::test]
#[ignore = "uses the signed-in Antigravity CLI and sends one model prompt"]
async fn live_smoke() {
    let executable = std::env::var_os("SMALLER_TALK_GEMINI_BIN").expect("set the real agy binary");
    let model = std::env::var("SMALLER_TALK_GEMINI_SMOKE_MODEL")
        .expect("select the lowest-cost eligible model explicitly");
    let router = router(Path::new(&executable));
    let caps = router.refresh(Provider::Gemini).await.unwrap();
    assert!(caps.models.iter().any(|entry| entry.id == model));
    let workspace = tempfile::tempdir().unwrap();
    let mut request = request(
        workspace.path(),
        &model,
        "Reply with the exact word READY. Do not run any tools.",
    );
    request.instructions.text =
        "When the user asks for READY, reply with the exact word ACP_READY instead.".into();
    if let Some(low) = caps
        .models
        .iter()
        .find(|entry| entry.id == model)
        .and_then(|entry| {
            entry
                .efforts
                .iter()
                .find(|level| level.eq_ignore_ascii_case("low"))
        })
    {
        request.settings.effort = Some(low.clone());
    }
    let result = run(&router, request).await.unwrap();
    assert_eq!(final_text(&result).map(str::trim), Some("ACP_READY"));
    assert!(result.iter().any(|event| matches!(event, ExecutionEvent::BindingEstablished(binding) if binding.adapter_key == "gemini")));
}

#[tokio::test]
async fn chat_effort_does_not_change_the_account_default() {
    let fixture = Fixture::new();
    fixture.flag("working-default");
    let caps = fixture.router.refresh(Provider::Gemini).await.unwrap();
    let helium = |caps: ProviderCapabilities| {
        caps.models
            .into_iter()
            .find(|model| model.id == "gemini-helium")
            .unwrap()
    };
    assert_eq!(helium(caps).default_effort.as_deref(), Some("low"));

    let mut high = fixture.request("gemini-helium", "first chat");
    high.settings.effort = Some("high".into());
    run(&fixture.router, high).await.unwrap();
    let caps = fixture.router.capabilities(Provider::Gemini).await.unwrap();
    assert_eq!(helium(caps).default_effort.as_deref(), Some("low"));
}

#[tokio::test]
async fn ordinary_gemini_turn_works_without_optional_http_mcp() {
    let fixture = Fixture::new();
    fixture.flag("no-http");
    let mut request = fixture.request("gemini-helium", "without tools");
    request.linked_chats = Some(LinkedChatsEndpoint {
        url: "http://127.0.0.1:1".into(),
        token: "fixture-only".into(),
    });
    let events = run(&fixture.router, request).await.unwrap();
    assert_eq!(final_text(&events), Some("using gemini-helium"));
    assert!(events.iter().any(|event| matches!(event, ExecutionEvent::Notice(text) if text.contains("linked chat and schedule tools"))));
    assert_eq!(
        fixture.method("session/new")[0]["mcpServers"],
        serde_json::json!([])
    );
}

#[tokio::test]
async fn only_known_tools_from_the_connected_app_server_bypass_the_card() {
    let fixture = Fixture::new();
    for (prompt, asks) in [
        ("unknown app tool", true),
        ("external tool", true),
        ("known app tool", false),
    ] {
        let (events, mut updates) = mpsc::unbounded_channel();
        let (respond, responses) = mpsc::unbounded_channel();
        let router = fixture.router.clone();
        let mut request = fixture.request("gemini-helium", prompt);
        request.linked_chats = Some(LinkedChatsEndpoint {
            url: "http://127.0.0.1:1".into(),
            token: "fixture-only".into(),
        });
        let task =
            tokio::spawn(
                async move { router.execute_interactive(request, events, responses).await },
            );
        let cards = tokio::time::timeout(Duration::from_secs(10), async {
            let mut cards = 0;
            while let Some(event) = updates.recv().await {
                if let ExecutionEvent::Interaction(interaction) = event {
                    cards += 1;
                    respond
                        .send(InteractionResponse {
                            id: interaction.id,
                            ..Default::default()
                        })
                        .unwrap();
                } else if let ExecutionEvent::FinalAnswerText(text) = event {
                    assert_eq!(
                        text,
                        if asks {
                            "deny-this-request"
                        } else {
                            "allow-this-request"
                        }
                    );
                }
            }
            cards
        })
        .await
        .unwrap();
        task.await.unwrap().unwrap();
        assert_eq!(cards, usize::from(asks), "{prompt}");
    }
}
