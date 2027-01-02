//! Antigravity ACP through the public router, with a scripted CLI in place of Google.
#![cfg(unix)]
use serde_json::Value;
use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::*;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::mpsc;

const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, sys
root = os.path.dirname(os.path.abspath(__file__))
if sys.argv[1:] == ['--version']:
    print('1.6.7')
    sys.exit(0)
def record(frame):
    with open(os.path.join(root, 'rpc.log'), 'a') as log:
        log.write(json.dumps(frame) + '\n')
if sys.argv[1:2] == ['--conversation']:
    args = sys.argv[1:]
    session = args[1]
    model = args[args.index('--model') + 1]
    record({'method': 'headless/compact', 'params': {'session': session, 'model': model, 'args':args}})
    assert args[args.index('--print') + 1] == '/compact'
    print(json.dumps({'event':'init','conversation_id':session,'init':{
        'model':model, 'expanded_commands':[{'name':'compact','type':'system'}]}}))
    if not os.path.exists(os.path.join(root, 'omit-checkpoint')):
        print(json.dumps({'event':'step_update','step_update':{
            'conversation_id':'another-session' if os.path.exists(os.path.join(root, 'wrong-checkpoint-session')) else session,
            'step_type':'checkpoint','state':'DONE'}}))
    print(json.dumps({'event':'result','result':{'conversation_id':session,'status':'SUCCESS'}}))
    sys.exit(0)
assert sys.argv[1:] == ['acp']
def send(**frame):
    print(json.dumps({'jsonrpc': '2.0', **frame}), flush=True)
def update(kind, **data):
    send(method='session/update', params={'sessionId': 'native-gemini',
                                          'update': {'sessionUpdate': kind, **data}})
def option(id, active, choices):
    return {'id': id, 'currentValue': active, 'options': [
        {'value': value, 'name': label, **flags} for value, label, flags in choices]}
model = 'unavailable-default'
mode = 'default'
effort = 'low'
def config():
    return {'configOptions': [
        option('model', model, [
            ('unavailable-default', 'Unavailable default', {}),
            ('gemini-helium', 'Gemini Helium', {}),
            ('gemini-hydrogen', 'Gemini Hydrogen', {}),
            ('disabled-model', 'Disabled', {'disabled': True}),
            ('', 'Broken entry', {})]),
        option('thought_level', effort, [(level, level.title(), {}) for level in ('low', 'high')]),
        option('mode', mode, [(kind, kind, {}) for kind in ('default', 'plan')])]}
def say(text):
    update('agent_message_chunk', content={'type': 'text', 'text': text})
for line in sys.stdin:
    frame = json.loads(line)
    record(frame)
    method = frame.get('method')
    params = frame.get('params', {})
    if method == 'session/cancel':
        break
    request_id = frame['id']
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {
            'promptCapabilities': {'image': True}, 'mcpCapabilities': {'http': True},
            'sessionCapabilities': {'resume': {}, 'close': {}},
            '_meta': {'antigravity': {'systemPrompt': {'append': True}}}}}
        if os.path.exists(os.path.join(root, 'session-options')):
            result['agentCapabilities']['sessionCapabilities']['options'] = {}
    elif method == 'session/options':
        assert 'mcpServers' not in params
        result = config()
    elif method in ('session/new', 'session/resume'):
        if os.path.exists(os.path.join(root, 'signed-out')):
            send(id=request_id, error={'code': -32000, 'message': 'Authentication required'})
            continue
        if os.path.exists(os.path.join(root, 'session-options')):
            assert len(params['configOptions']) == 1
            chosen = params['configOptions'][0]
            assert chosen['configId'] == 'model'
            model = chosen['value']
        result = {'sessionId': 'native-gemini', **config()}
    elif method == 'session/set_config_option':
        choice = params['value']
        if choice == 'unavailable-default' or os.path.exists(os.path.join(root, 'reject-' + choice)):
            send(id=request_id, error={'code': -32602, 'message': 'This model is unavailable'})
            continue
        if params['configId'] == 'model':
            if not os.path.exists(os.path.join(root, 'ignore-selection')):
                model = choice
        elif params['configId'] == 'mode':
            mode = choice
        elif params['configId'] == 'thought_level':
            effort = choice
        result = config()
    elif method == 'session/close':
        result = {}
    elif method == 'session/prompt':
        text = params['prompt'][-1]['text']
        if text in ('permission', 'deny silently'):
            send(id='permission', method='session/request_permission',
                 params={'sessionId': 'native-gemini', 'toolCall': {'title': 'Edit fixture'},
                         'options': [{'kind': 'allow_always', 'optionId': 'persist-rule'},
                                     {'kind': 'allow_once', 'optionId': 'allow-this-request'},
                                     {'kind': 'reject_once', 'optionId': 'deny-this-request'}]})
            answer = json.loads(sys.stdin.readline())
            record(answer)
            if text == 'permission':
                say(answer['result']['outcome']['optionId'])
        elif text == 'cancel':
            say('partial')
            continue
        else:
            assert model in ('gemini-helium', 'gemini-hydrogen'), model
            say('using ')
            say(model)
        result = {'stopReason': 'end_turn'}
    else:
        raise AssertionError(method)
    send(id=request_id, result=result)
"#;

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
