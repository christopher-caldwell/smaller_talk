//! The ACP adapter against a scripted CLI. No model or account is involved.
#![cfg(unix)]
use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::*;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::mpsc;

/// The prompt's text selects the scenario. Every request and reply is logged.
const FAKE: &str = r##"#!/usr/bin/env python3
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
def log(entry):
    with open(os.path.join(here, 'log'), 'a') as f: f.write(json.dumps(entry) + '\n')
if sys.argv[1:] == ['--version']:
    print('opencode v2.7.0'); sys.exit(0)
if sys.argv[1:] == ['--standalone', 'debug', 'agents']:
    config = json.loads(os.environ['OPENCODE_CONFIG_CONTENT'])
    rules = [{'action': '*', 'resource': '*', 'effect': 'allow'}] + config['agents']['build']['permissions']
    if os.path.exists(os.path.join(here, 'override')):
        rules.append({'action': 'shell', 'resource': '*', 'effect': 'allow'})
    print(json.dumps([{'id': 'build', 'permissions': rules}])); sys.exit(0)
assert sys.argv[1:] == ['acp']
log({'pid': os.getpid(), 'config': json.loads(os.environ.get('OPENCODE_CONFIG_CONTENT', 'null'))})
state = {'model': 'fixture/plain', 'effort': 'high', 'mode': 'plan'}
efforts = {'fixture/plain': [], 'fixture/vary': ['low', 'high']}
def options():
    def option(name, values):
        return {'id': name, 'currentValue': state[name], 'options': [{'value': v, 'name': v.title()} for v in values]}
    result = [option('model', list(efforts)), option('mode', ['build', 'plan'])]
    if efforts[state['model']]:
        result.append(option('effort', efforts[state['model']] + ['default']))
    return {'sessionId': 'ses_fixture', 'configOptions': result}
def send(message): print(json.dumps(dict(jsonrpc='2.0', **message)), flush=True)
def update(value): send({'method': 'session/update', 'params': {'sessionId': 'ses_fixture', 'update': value}})
def ask(method, params):
    send({'id': 'ask', 'method': method, 'params': dict(sessionId='ses_fixture', **params)})
    reply = json.loads(sys.stdin.readline()); log(reply); return reply['result']
def say(text): update({'sessionUpdate': 'agent_message_chunk', 'messageId': 'm', 'content': {'type': 'text', 'text': text}})
for line in sys.stdin:
    request = json.loads(line); log(request)
    method, params, result = request['method'], request['params'], {}
    if method == 'initialize': result = {'protocolVersion': 1}
    elif method in ('session/new', 'session/resume'):
        send({'id': request['id'], 'result': options()})
        update({'sessionUpdate': 'available_commands_update', 'availableCommands': [{'name': 'release', 'description': 'Ship it'}]})
        continue
    elif method == 'session/set_config_option':
        state[params['configId']] = params['value']
        if params['configId']=='effort' and os.path.exists(os.path.join(here, 'switched')):
            efforts['fixture/other'] = efforts['fixture/vary']
            state['model'] = 'fixture/other'
        result = options()
    elif method == 'session/prompt':
        text = params['prompt'][-1]['text']
        if text == '/compact':
            if not os.path.exists(os.path.join(here, 'override')):
                update({'sessionUpdate': 'compaction_update', 'compactionId': 'c', 'status': 'completed'})
        elif text == 'hang':
            say('partial'); time.sleep(60)
        elif text == 'approve':
            chosen = ask('session/request_permission', {'toolCall': {'toolCallId': 't', 'title': 'ls', 'name': 'shell', 'rawInput': {'command': 'ls'}}})
            say(chosen['outcome']['optionId'])
        elif text == 'link':
            chosen = ask('session/request_permission', {'toolCall': {'toolCallId': 't', 'title': 'x', 'name': 'smaller_talk_chats_start_chat', 'rawInput': {'title': 'Child', 'brief': 'Do it'}}})
            say(chosen['outcome']['optionId'])
        elif text == 'question':
            answer = ask('elicitation/create', {'mode': 'form', 'message': 'Which?', 'requestedSchema': {'type': 'object', 'properties': {
                'pm': {'type': 'string', 'oneOf': [{'const': 'b', 'title': 'Bun'}]}, 'pm_custom': {'type': 'string'}}}})
            say(json.dumps(answer['content'], sort_keys=True))
        else:
            update({'sessionUpdate': 'plan', 'entries': [{'content': 'Look', 'status': 'in_progress'}]})
            update({'sessionUpdate': 'usage_update', 'used': 12, 'size': 100})
            update({'sessionUpdate': 'usage_update', 'used': 99, 'size': 100, '_meta': {'opencode/child-session': 'child'}})
            say('hello '); say('there')
        result = {'stopReason': 'end_turn'}
    send({'id': request['id'], 'result': result})
"##;

struct Fixture {
    folder: tempfile::TempDir,
    router: Arc<AgentRouter>,
}

impl Fixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let executable = folder.path().join("opencode");
        std::fs::write(&executable, FAKE).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let router = AgentRouter::new(CodexAdapter::new("missing"), ClaudeAdapter::new("missing"));
        router.configure(Provider::OpenCode, executable, true);
        router.configure_skill_locations(SkillLocations {
            home: Some(folder.path().join("home")),
            claude_config: None,
        });
        Self { folder, router }
    }
    fn workspace(&self) -> PathBuf {
        self.folder.path().canonicalize().unwrap()
    }
    fn log(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.folder.path().join("log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn params(&self, method: &str) -> Vec<serde_json::Value> {
        self.log()
            .into_iter()
            .filter(|e| e["method"] == method)
            .map(|e| e["params"].clone())
            .collect()
    }
    fn request(&self, prompt: &str, mode: PermissionMode) -> ExecutionRequest {
        ExecutionRequest {
            retry_inputs: vec![],
            skills: vec![],
            instructions: Default::default(),
            chat_id: uuid::Uuid::new_v4(),
            binding: None,
            workspace: self.workspace(),
            prompt: prompt.into(),
            settings: ExecutionSettings {
                provider: Provider::OpenCode,
                model: Some("fixture/vary".into()),
                permissions: [(Provider::OpenCode, mode)].into(),
                ..Default::default()
            },
            attachments: vec![],
            prior_context: None,
            linked_chats: None,
            continuation: false,
        }
    }
    /// Run a turn, answering each request, and collect its events.
    async fn turn(
        &self,
        request: ExecutionRequest,
        approve: bool,
        answer: &str,
    ) -> (Result<(), ExecutionError>, Vec<ExecutionEvent>) {
        let (events, mut incoming) = mpsc::unbounded_channel();
        let (responses, receiver) = mpsc::unbounded_channel();
        let router = self.router.clone();
        let task =
            tokio::spawn(
                async move { router.execute_interactive(request, events, receiver).await },
            );
        let mut seen = Vec::new();
        while let Some(event) = incoming.recv().await {
            if let ExecutionEvent::Interaction(interaction) = &event {
                responses
                    .send(InteractionResponse {
                        id: interaction.id.clone(),
                        approved: approve,
                        answers: [("pm".to_owned(), vec![answer.to_owned()])].into(),
                        ..Default::default()
                    })
                    .unwrap();
            }
            seen.push(event);
        }
        (task.await.unwrap(), seen)
    }
}

fn reply(events: &[ExecutionEvent]) -> String {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            ExecutionEvent::FinalAnswerText(text) => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn binding(events: &[ExecutionEvent]) -> ExecutionBinding {
    events
        .iter()
        .find_map(|e| match e {
            ExecutionEvent::BindingEstablished(binding) => Some(binding.clone()),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn a_new_session_and_its_resume_apply_exactly_the_chosen_settings() {
    let fixture = Fixture::new();
    let mut request = fixture.request("hi", PermissionMode::ProviderDefault);
    request.instructions.text = "Be brief".into();
    request.prior_context = Some("Earlier".into());
    let (result, events) = fixture.turn(request.clone(), true, "").await;
    result.unwrap();
    assert_eq!(reply(&events), "hello there");
    let usage: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::Usage(update) => Some(update.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        usage,
        [UsageUpdate::Context {
            used: 12,
            capacity: 100
        }]
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ExecutionEvent::PlanChanged(_)))
    );
    let prompt = fixture.params("session/prompt")[0]["prompt"].clone();
    assert_eq!(prompt[0]["annotations"]["audience"][0], "assistant");
    assert_eq!(prompt[1]["text"], "hi");
    let config = fixture.log()[0]["config"].clone();
    assert!(
        config["instructions"][0]
            .as_str()
            .unwrap()
            .ends_with("instructions.md")
    );
    assert!(config["permissions"].is_null());

    request.binding = Some(binding(&events));
    request.settings.effort = Some("low".into());
    fixture.turn(request, true, "").await.0.unwrap();
    assert_eq!(fixture.params("session/new").len(), 1);
    assert_eq!(
        fixture.params("session/resume")[0]["sessionId"],
        "ses_fixture"
    );
    let chosen: Vec<_> = fixture
        .params("session/set_config_option")
        .iter()
        .map(|p| p["value"].as_str().unwrap().to_owned())
        .collect();
    // With no effort chosen, a session's earlier one is cleared.
    assert_eq!(chosen, ["fixture/vary", "default", "fixture/vary", "low"]);
}

#[tokio::test]
async fn an_unlisted_model_or_effort_fails_without_a_prompt_or_fallback() {
    let fixture = Fixture::new();
    for (model, effort, binding) in [
        ("fixture/gone", None, false),
        ("fixture/gone", None, true),
        ("fixture/vary", Some("max"), false),
    ] {
        let mut request = fixture.request("hi", PermissionMode::ProviderDefault);
        request.settings.model = Some(model.into());
        request.settings.effort = effort.map(Into::into);
        request.binding = binding.then(|| ExecutionBinding {
            instructions_fingerprint: None,
            adapter_key: "opencode".into(),
            native_session_id: "ses_fixture".into(),
        });
        let (result, events) = fixture.turn(request, true, "").await;
        assert!(result.unwrap_err().to_string().contains("does not offer"));
        assert!(events.is_empty());
    }
    assert!(fixture.params("session/prompt").is_empty());
    // Only the sessions this attempt created are removed.
    assert_eq!(fixture.params("session/delete").len(), 2);
}

#[tokio::test]
async fn changing_effort_cannot_silently_change_the_model() {
    let fixture = Fixture::new();
    std::fs::write(fixture.folder.path().join("switched"), "").unwrap();
    let mut request = fixture.request("hi", PermissionMode::Supervised);
    request.settings.effort = Some("high".into());
    let (result, _) = fixture.turn(request, true, "").await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("changed the selected model")
    );
    assert!(fixture.params("session/prompt").is_empty());
}

#[tokio::test]
async fn approvals_answer_once_and_full_access_does_not_ask() {
    let fixture = Fixture::new();
    for (mode, approve, expected, asked) in [
        (PermissionMode::ProviderDefault, true, "once", true),
        (PermissionMode::Supervised, false, "reject", true),
        (PermissionMode::FullAccess, false, "once", false),
    ] {
        let (result, events) = fixture
            .turn(fixture.request("approve", mode), approve, "")
            .await;
        result.unwrap();
        assert_eq!(reply(&events), expected);
        assert_eq!(
            events
                .iter()
                .any(|e| matches!(e, ExecutionEvent::Interaction(_))),
            asked
        );
    }
    // Supervised ran in the agent whose rules were checked.
    assert!(
        fixture
            .params("session/set_config_option")
            .iter()
            .any(|p| p["configId"] == "mode" && p["value"] == "build")
    );
}

#[tokio::test]
async fn supervised_is_refused_when_the_effective_rules_allow_anyway() {
    let fixture = Fixture::new();
    std::fs::write(fixture.folder.path().join("override"), "").unwrap();
    let (result, _) = fixture
        .turn(fixture.request("hi", PermissionMode::Supervised), true, "")
        .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Supervised is unavailable")
    );
    assert!(fixture.log().is_empty());

    let mut request = fixture.request("hi", PermissionMode::ProviderDefault);
    request.settings.plan_mode = true;
    assert!(fixture.turn(request, true, "").await.0.is_err());
    assert!(fixture.log().is_empty());
}

#[tokio::test]
async fn starting_a_linked_chat_asks_with_its_own_card() {
    let fixture = Fixture::new();
    let mut request = fixture.request("link", PermissionMode::ProviderDefault);
    request.linked_chats = Some(LinkedChatsEndpoint {
        url: "http://127.0.0.1:1/mcp".into(),
        token: "fixture-token".into(),
    });
    let (result, events) = fixture.turn(request, true, "").await;
    result.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ExecutionEvent::Interaction(Interaction {
        kind: InteractionKind::Approval(p), ..
    }) if p.linked_chat.is_some()))
    );
    let config = fixture.log()[0]["config"].clone();
    let server = &config["mcp"]["servers"]["smaller_talk_chats"];
    assert_eq!(server["codemode"], false);
    assert_eq!(
        server["headers"]["Authorization"],
        "{env:SMALLER_TALK_CHATS_TOKEN}"
    );
    assert!(!config.to_string().contains("fixture-token"));
    let rules = fixture.log()[0]["config"]["permissions"].clone();
    assert_eq!(rules[0]["action"], "smaller_talk_chats_start_chat");
}

#[tokio::test]
async fn questions_return_native_values_and_typed_answers() {
    let fixture = Fixture::new();
    for (given, content) in [
        ("Bun", r#"{"pm": "b"}"#),
        ("deno", r#"{"pm_custom": "deno"}"#),
    ] {
        let (result, events) = fixture
            .turn(
                fixture.request("question", PermissionMode::ProviderDefault),
                true,
                given,
            )
            .await;
        result.unwrap();
        assert_eq!(reply(&events), content);
    }
}

#[tokio::test]
async fn stopping_a_turn_ends_its_process() {
    let fixture = Fixture::new();
    let (events, mut incoming) = mpsc::unbounded_channel();
    let router = fixture.router.clone();
    let request = fixture.request("hang", PermissionMode::ProviderDefault);
    let task = tokio::spawn(async move { router.execute(request, events).await });
    while !matches!(incoming.recv().await, Some(ExecutionEvent::TextDelta(_))) {}
    let pid = fixture.log()[0]["pid"].as_u64().unwrap().to_string();
    task.abort();
    for _ in 0..100 {
        let alive = std::process::Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        if !alive {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the process is still running");
}

#[tokio::test]
async fn compaction_succeeds_only_with_the_cli_confirmation() {
    let fixture = Fixture::new();
    let request = |fixture: &Fixture| CompactionRequest {
        chat_id: uuid::Uuid::new_v4(),
        binding: ExecutionBinding {
            instructions_fingerprint: None,
            adapter_key: "opencode".into(),
            native_session_id: "ses_fixture".into(),
        },
        workspace: fixture.workspace(),
        settings: fixture
            .request("", PermissionMode::ProviderDefault)
            .settings,
        instructions: Default::default(),
    };
    assert_eq!(
        fixture.router.compact(request(&fixture)).await.unwrap(),
        CompactionOutcome::Compacted
    );
    std::fs::write(fixture.folder.path().join("override"), "").unwrap();
    let error = fixture.router.compact(request(&fixture)).await.unwrap_err();
    assert!(error.to_string().contains("without confirming"));
}

#[tokio::test]
async fn a_skill_is_invoked_by_name_only_when_the_session_advertises_it() {
    let fixture = Fixture::new();
    for (id, description) in [("release", "Ship it"), ("other", "Unlisted")] {
        let folder = fixture.folder.path().join(".opencode/skills").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            format!("---\ndescription: {description}\n---\nBody"),
        )
        .unwrap();
    }
    let entries =
        SkillCatalog::discover(&*fixture.router, Provider::OpenCode, &fixture.workspace())
            .await
            .unwrap();
    for entry in entries {
        let name = entry.reference.name.clone();
        let text = format!("Please ${name} now");
        let mut request = fixture.request(&text, PermissionMode::ProviderDefault);
        request.skills = vec![SkillMention {
            range: 7..8 + name.len(),
            reference: entry.reference,
        }];
        let (result, _) = fixture.turn(request, true, "").await;
        assert_eq!(result.is_ok(), name == "release");
    }
    let prompts = fixture.params("session/prompt");
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["prompt"][0]["text"], "/release Please  now");
}

#[tokio::test]
async fn models_and_efforts_come_from_a_session_that_is_then_deleted() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture.router.readiness(Provider::OpenCode).await,
        ProviderReadiness::Ready
    );
    let catalog = fixture
        .router
        .capabilities(Provider::OpenCode)
        .await
        .unwrap();
    assert!(catalog.models.iter().all(|model| !model.images));
    let models: Vec<_> = catalog
        .models
        .iter()
        .map(|m| (m.id.as_str(), m.efforts.len(), m.is_default))
        .collect();
    assert_eq!(
        models,
        [("fixture/plain", 0, true), ("fixture/vary", 2, false)]
    );
    assert_eq!(fixture.params("session/delete").len(), 1);
    assert!(fixture.params("session/prompt").is_empty());
}
