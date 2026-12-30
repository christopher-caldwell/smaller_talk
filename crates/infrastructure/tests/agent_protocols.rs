#![cfg(unix)]
use smaller_talk_application::{ExecutionAdapter, ExecutionEvent, ExecutionRequest};
use smaller_talk_domain::*;
use smaller_talk_infrastructure::{ClaudeAdapter, CodexAdapter};
use std::{path::PathBuf, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

fn executable(root: &std::path::Path, name: &str, source: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join(name);
    std::fs::write(&path, source).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}
fn request(root: &std::path::Path, provider: Provider) -> ExecutionRequest {
    let image = root.join("image.png");
    std::fs::write(&image, b"image-data").unwrap();
    ExecutionRequest {
        continuation: false,
        skills: Vec::new(),
        retry_inputs: Vec::new(),
        instructions: InstructionSnapshot {
            text: "APP_RULE_FIXTURE".into(),
            ..Default::default()
        },
        chat_id: Uuid::new_v4(),
        binding: None,
        workspace: root.into(),
        prompt: "Current question".into(),
        settings: ExecutionSettings {
            provider,
            model: Some("fixture-model".into()),
            effort: Some("low".into()),
            plan_mode: true,
            permissions: Default::default(),
        },
        attachments: vec![Attachment {
            id: "image".into(),
            name: "image.png".into(),
            path: image,
            mime_type: "image/png".into(),
            byte_len: 10,
            preview_path: None,
        }],
        prior_context: Some("Saved visible context".into()),
        linked_chats: None,
    }
}

async fn run(
    agent: impl ExecutionAdapter + 'static,
    request: ExecutionRequest,
) -> Vec<ExecutionEvent> {
    let (events, mut stream) = mpsc::unbounded_channel();
    let (answers, receiver) = mpsc::unbounded_channel();
    let task =
        tokio::spawn(async move { agent.execute_interactive(request, events, receiver).await });
    let mut observed = vec![];
    while let Some(event) = tokio::time::timeout(Duration::from_secs(15), stream.recv())
        .await
        .unwrap()
    {
        if let ExecutionEvent::Interaction(interaction) = &event {
            let mut response = InteractionResponse {
                id: interaction.id.clone(),
                approved: true,
                ..Default::default()
            };
            if let InteractionKind::Questions(questions) = &interaction.kind {
                for question in questions {
                    response
                        .answers
                        .insert(question.id.clone(), vec!["Blue".into()]);
                }
            }
            answers.send(response).unwrap();
        }
        observed.push(event);
    }
    task.await.unwrap().unwrap();
    observed
}

#[tokio::test]
async fn codex_native_images_plan_settings_questions_and_approvals_round_trip() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "codex-fixture",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda value:print(json.dumps(value),flush=True)
read=lambda:json.loads(sys.stdin.readline())
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':
  assert r['params']['capabilities']['experimentalApi']
  send({'id':-1,'error':{'message':'unrelated response'}})
  send({'id':r['id'],'result':{}})
 elif m=='thread/start':
  assert r['params']['developerInstructions']=='APP_RULE_FIXTURE'
  send({'id':-1,'result':{'thread':{'id':'wrong-thread'}}})
  assert r['params']['config']=={'tools':{'update_plan':{'enabled':True}}},r['params']
  send({'id':r['id'],'result':{'thread':{'id':'native-codex'}}})
 elif m=='turn/start':
  p=r['params'];assert p['threadId']=='native-codex';assert p['model']=='fixture-model';assert p['effort']=='low'
  assert p['collaborationMode']['mode']=='plan'
  assert p['collaborationMode']['settings']['developer_instructions'] is None
  assert p['input'][1]['type']=='localImage'
  assert 'Saved visible context' in p['input'][0]['text']
  send({'id':r['id'],'result':{'turn':{'id':'turn'}}})
  send({'method':'item/reasoning/summaryTextDelta','params':{'delta':'Thinking'}})
  send({'id':4,'method':'item/tool/requestUserInput','params':{'questions':[{'id':'color','question':'Which color?','options':[{'label':'Blue'}]},{'id':'private','question':'Private value?','isSecret':True}]}})
  a=read();assert a['id']==4;assert a['result']['answers']['color']['answers']==['Blue'];assert a['result']['answers']['private']['answers']==['Blue']
  send({'id':'approve','method':'item/commandExecution/requestApproval','params':{'command':'read a file'}})
  a=read();assert a['result']['decision']=='accept'
  send({'method':'item/agentMessage/delta','params':{'threadId':'native-codex','delta':'Answered Blue'}})
  send({'method':'turn/completed','params':{'threadId':'native-codex','turn':{'status':'completed'}}})
"##,
    );
    let events = run(
        CodexAdapter::new(script),
        request(temp.path(), Provider::Codex),
    )
    .await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, ExecutionEvent::Interaction(_)))
            .count(),
        2
    );
    assert!(events.contains(&ExecutionEvent::Activity(Activity::Thinking)));
    assert!(events.contains(&ExecutionEvent::TextDelta("Answered Blue".into())));
    assert!(events.contains(&ExecutionEvent::QuestionAnswered(
        "Blue\n\n[Private answer]".into()
    )));
}

#[tokio::test]
async fn codex_completed_text_items_keep_markdown_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "codex-item-boundaries",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda value:print(json.dumps(value),flush=True)
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({'id':r['id'],'result':{}})
 elif m=='thread/start':send({'id':r['id'],'result':{'thread':{'id':'thread'}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':'turn'}}})
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','itemId':'first','delta':'First paragraph.'}})
  send({'method':'item/completed','params':{'item':{'id':'first','type':'agentMessage','text':'First paragraph.'}}})
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','itemId':'second','delta':'# Final answer'}})
  send({'method':'item/completed','params':{'item':{'id':'second','type':'agentMessage','text':'# Final answer'}}})
  send({'method':'turn/completed','params':{'threadId':'thread','turn':{'status':'completed'}}})
"##,
    );
    let events = run(
        CodexAdapter::new(script),
        request(temp.path(), Provider::Codex),
    )
    .await;
    assert!(events.contains(&ExecutionEvent::TextSnapshot(
        "First paragraph.\n\n# Final answer".into()
    )));
    let mut visible = String::new();
    let mut heading_streamed_with_boundary = false;
    for event in &events {
        match event {
            ExecutionEvent::TextDelta(delta) => visible.push_str(delta),
            ExecutionEvent::TextSnapshot(snapshot) => visible.clone_from(snapshot),
            _ => {}
        }
        if visible.contains("# Final answer") {
            heading_streamed_with_boundary = visible.contains("First paragraph.\n\n# Final answer");
            break;
        }
    }
    assert!(heading_streamed_with_boundary, "{visible:?}");
}

#[tokio::test]
async fn claude_native_images_metadata_questions_plan_exit_and_stream_deduplication() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "claude-fixture",
        r##"#!/usr/bin/env python3
import base64,json,sys
send=lambda value:print(json.dumps(value),flush=True)
read=lambda:json.loads(sys.stdin.readline())
for line in sys.stdin:
 r=json.loads(line)
 if r['type']=='control_request':
  send({'type':'control_response','response':{'subtype':'success','request_id':r['request_id'],'response':{'models':[{'value':'default','resolvedModel':'fixture-model','displayName':'Fixture model','supportsEffort':True,'supportedEffortLevels':['low','high']}]}}})
 elif r['type']=='user':
  assert '--permission-mode' in sys.argv and sys.argv[sys.argv.index('--permission-mode')+1]=='plan'
  assert sys.argv[sys.argv.index('--append-system-prompt')+1]=='APP_RULE_FIXTURE'
  assert r['session_id'] is None and r['parent_tool_use_id'] is None and r['message']['role']=='user'
  c=r['message']['content']
  assert len(c)==2 and c[0]['text'].startswith('Saved visible context\n\nCurrent user message:\nCurrent question')
  assert c[1]['source']['media_type']=='image/png';assert base64.b64decode(c[1]['source']['data'])==b'image-data'
  send({'type':'system','subtype':'init','session_id':'native-claude'})
  send({'type':'control_request','request_id':'q','request':{'subtype':'can_use_tool','tool_name':'AskUserQuestion','input':{'questions':[{'question':'Which color?','options':[{'label':'Blue'}]}]}}})
  a=read();assert a['response']['response']['updatedInput']['answers']['Which color?']=='Blue'
  send({'type':'control_request','request_id':'plan','request':{'subtype':'can_use_tool','tool_name':'ExitPlanMode','input':{'plan':'Use Blue'}}})
  a=read();assert a['response']['response']['behavior']=='allow'
  send({'type':'stream_event','event':{'type':'message_start','message':{'id':'answer'}}})
  send({'type':'stream_event','event':{'type':'content_block_start','content_block':{'type':'thinking'}}})
  send({'type':'stream_event','event':{'type':'content_block_delta','delta':{'type':'text_delta','text':'Answered Blue'}}})
  send({'type':'assistant','message':{'id':'answer','content':[{'type':'text','text':'Answered Blue'}]}})
  send({'type':'result','is_error':False})
"##,
    );
    let agent = ClaudeAdapter::new(&script);
    let caps = agent.capabilities(Provider::Claude).await.unwrap();
    assert_eq!(caps.models[0].id, "fixture-model");
    assert_eq!(caps.models[0].efforts, ["low", "high"]);
    let events = run(agent, request(temp.path(), Provider::Claude)).await;
    let output: String = events
        .iter()
        .filter_map(|e| {
            if let ExecutionEvent::TextDelta(t) = e {
                Some(t.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(output, "Answered Blue");
    assert!(events.contains(&ExecutionEvent::QuestionAnswered("Blue".into())));
    assert!(events.contains(&ExecutionEvent::Activity(Activity::Thinking)));
    assert!(events.iter().any(|e| matches!(
        e,
        ExecutionEvent::Interaction(Interaction {
            kind: InteractionKind::LeavePlan { .. },
            ..
        })
    )));
}

#[tokio::test]
async fn codex_discovery_uses_advertised_efforts_and_filters_hidden_models() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "catalog-fixture",
        r##"#!/usr/bin/env python3
import json,sys
for line in sys.stdin:
 r=json.loads(line)
 if r.get('method')=='initialize':print(json.dumps({'id':r['id'],'result':{}}),flush=True)
 elif r.get('method')=='model/list':print(json.dumps({'id':r['id'],'result':{'data':[{'id':'visible','model':'visible','displayName':'Visible','isDefault':True,'supportedReasoningEfforts':[{'reasoningEffort':'low'},{'reasoningEffort':'medium'}],'defaultReasoningEffort':'medium','inputModalities':['text']},{'id':'hidden','hidden':True}],'nextCursor':None}}),flush=True)
"##,
    );
    let caps = CodexAdapter::new(script)
        .capabilities(Provider::Codex)
        .await
        .unwrap();
    assert_eq!(caps.models.len(), 1);
    assert!(!caps.models[0].images);
    assert_eq!(caps.models[0].default_effort.as_deref(), Some("medium"));
}

#[tokio::test]
async fn completed_plan_replaces_its_streamed_draft() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "plan-fixture",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda value:print(json.dumps(value),flush=True)
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({'id':r['id'],'result':{}})
 elif m=='thread/start':send({'id':r['id'],'result':{'thread':{'id':'thread'}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':'turn'}}})
  send({'method':'item/plan/delta','params':{'threadId':'thread','itemId':'plan','delta':'Draft plan'}})
  send({'method':'turn/plan/updated','params':{'threadId':'thread','turnId':'turn','explanation':'Start with the failing test','plan':[{'step':'Read','status':'completed'},{'step':'Fix','status':'inProgress'},{'step':'Test','status':'pending'}]}})
  send({'method':'item/completed','params':{'item':{'id':'plan','type':'plan','text':'Final authoritative plan'}}})
  send({'method':'turn/completed','params':{'threadId':'thread','turn':{'status':'completed'}}})
"##,
    );
    let events = run(
        CodexAdapter::new(script),
        request(temp.path(), Provider::Codex),
    )
    .await;
    assert!(events.contains(&ExecutionEvent::TextDelta("Draft plan".into())));
    assert!(events.contains(&ExecutionEvent::TextSnapshot(
        "Final authoritative plan".into()
    )));
    let step = |text: &str, status| PlanStep {
        text: text.into(),
        active_form: None,
        status,
    };
    assert!(
        events.contains(&ExecutionEvent::PlanChanged(PlanChange::Replace(vec![
            step("Read", StepStatus::Completed),
            step("Fix", StepStatus::InProgress),
            step("Test", StepStatus::Pending),
        ])))
    );
    assert!(
        events.contains(&ExecutionEvent::PlanChanged(PlanChange::Explain(Some(
            "Start with the failing test".into()
        ))))
    );
}

#[tokio::test]
async fn codex_steering_uses_expected_turn_and_structured_images() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "steer-codex",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({'id':r['id'],'result':{}})
 elif m=='thread/start':send({'id':r['id'],'result':{'thread':{'id':'thread'}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':'native-turn'}}})
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','itemId':'before','delta':'Before'}})
 elif m=='turn/steer':
  assert r['params']['expectedTurnId']=='native-turn'
  assert r['params']['input'][1]['type']=='localImage'
  send({'id':r['id'],'result':{'turnId':'native-turn'}})
  send({'method':'item/completed','params':{'item':{'id':'before','type':'agentMessage','text':'Before'}}})
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','itemId':'after','delta':'After'}})
  send({'method':'item/completed','params':{'item':{'id':'after','type':'agentMessage','text':'After'}}})
  send({'method':'turn/completed','params':{'threadId':'thread','turn':{'status':'completed'}}})
"##,
    );
    verify_steering(
        CodexAdapter::new(script),
        request(temp.path(), Provider::Codex),
    )
    .await;
}

#[tokio::test]
async fn codex_skill_discovery_failure_rejects_steering_and_keeps_the_turn_running() {
    use smaller_talk_application::{SteerCommand, SteerInput, SteerOutcome};

    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "steer-discovery-error",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({'id':r['id'],'result':{}})
 elif m=='skills/list':send({'id':r['id'],'error':{'code':-32603,'message':'Synthetic discovery failure'}})
 elif m=='thread/start':send({'id':r['id'],'result':{'thread':{'id':'thread'}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':'native-turn'}}})
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','itemId':'before','delta':'Before'}})
 elif m=='turn/steer':
  assert r['params']['expectedTurnId']=='native-turn'
  assert r['params']['input']==[{'type':'text','text':'Continue','text_elements':[]}]
  send({'id':r['id'],'result':{'turnId':'native-turn'}})
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','itemId':'after','delta':'After'}})
  send({'method':'turn/completed','params':{'threadId':'thread','turn':{'status':'completed'}}})
"##,
    );
    let request = request(temp.path(), Provider::Codex);
    let workspace = request.workspace.clone();
    let (events, mut receiver) = mpsc::unbounded_channel();
    let (_, responses) = mpsc::unbounded_channel();
    let (controls, control_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        CodexAdapter::new(script)
            .execute_controlled(request, events, responses, control_rx)
            .await
    });
    let accepted_id = Uuid::new_v4();
    let mut rejected = false;
    let mut accepted = false;
    let mut continued = false;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = receiver.recv().await {
            match event {
                ExecutionEvent::TextDelta(text) if text == "Before" => {
                    let (result, response) = tokio::sync::oneshot::channel();
                    controls
                        .send(SteerCommand {
                            input: SteerInput {
                                id: Uuid::new_v4(),
                                prompt: "$review".into(),
                                attachments: vec![],
                                skills: vec![SkillMention {
                                    range: 0..7,
                                    reference: SkillReference {
                                        provider: Provider::Codex,
                                        name: "review".into(),
                                        path: workspace.join("SKILL.md"),
                                        workspace: workspace.clone(),
                                    },
                                }],
                            },
                            result,
                        })
                        .unwrap();
                    match response
                        .await
                        .expect("steering must receive a definite outcome")
                    {
                        SteerOutcome::Rejected(error) => {
                            assert!(error.contains("Synthetic discovery failure"))
                        }
                        other => panic!("expected rejection, got {other:?}"),
                    }
                    rejected = true;
                    let (result, response) = tokio::sync::oneshot::channel();
                    controls
                        .send(SteerCommand {
                            input: SteerInput {
                                id: accepted_id,
                                prompt: "Continue".into(),
                                attachments: vec![],
                                skills: vec![],
                            },
                            result,
                        })
                        .unwrap();
                    assert!(matches!(response.await.unwrap(), SteerOutcome::Accepted));
                }
                ExecutionEvent::InputAccepted(input) => {
                    assert_eq!(input.id, accepted_id);
                    accepted = true;
                }
                ExecutionEvent::TextDelta(text) if text == "After" => continued = true,
                _ => {}
            }
        }
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    assert!(rejected && accepted && continued);
}

#[tokio::test]
async fn claude_task_tools_report_plan_changes_from_the_main_conversation() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "tasks-claude",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
for line in sys.stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({'type':'control_response','response':{'subtype':'success','request_id':'initialize','response':{}}})
 elif r.get('type')=='user':
  send({'type':'user','uuid':r['uuid'],'message':r['message'],'session_id':'native'})
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'m1','content':[{'type':'tool_use','id':'call-1','name':'TaskCreate','input':{'subject':'Read code','description':'d','activeForm':'Reading code'}}]}})
  send({'type':'assistant','parent_tool_use_id':'agent','message':{'id':'s1','content':[{'type':'tool_use','id':'call-9','name':'TaskCreate','input':{'subject':'Subagent step'}}]}})
  send({'type':'user','parent_tool_use_id':None,'message':{'role':'user','content':[{'type':'tool_result','tool_use_id':'call-1','content':'Task #1 created successfully: Read code'}]}})
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'m2','content':[{'type':'tool_use','id':'call-2','name':'TaskUpdate','input':{'taskId':'1','status':'completed'}}]}})
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'m3','content':[{'type':'text','text':'Done'}]}})
  send({'type':'result','is_error':False,'result':'Done'})
"##,
    );
    let events = run(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    let changes: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event {
            ExecutionEvent::PlanChanged(change) => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(
        changes,
        [
            PlanChange::Create {
                call: "call-1".into(),
                step: PlanStep {
                    text: "Read code".into(),
                    active_form: Some("Reading code".into()),
                    status: StepStatus::Pending,
                },
            },
            PlanChange::Created {
                call: "call-1".into(),
                id: "1".into(),
            },
            PlanChange::Update {
                id: "1".into(),
                status: Some(StepStatus::Completed),
                text: None,
                active_form: None,
            },
        ]
    );
}

#[tokio::test]
async fn claude_steering_waits_for_replayed_uuid_and_both_result_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "steer-claude",
        r##"#!/usr/bin/env python3
import json,sys
assert '--replay-user-messages' in sys.argv
send=lambda v:print(json.dumps(v),flush=True)
initial=True
for line in sys.stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({'type':'control_response','response':{'subtype':'success','request_id':'initialize','response':{}}})
 elif r.get('type')=='user':
  send({'type':'user','uuid':r['uuid'],'message':r['message'],'session_id':'native'})
  if initial:
   initial=False
   send({'type':'assistant','message':{'id':'before','content':[{'type':'text','text':'Before'}]}})
  else:
   assert r['message']['content'][1]['type']=='image'
   assert r['message']['content'][1]['source']['type']=='base64'
   send({'type':'result','is_error':False})
   send({'type':'assistant','message':{'id':'after','content':[{'type':'text','text':'After'}]}})
   send({'type':'result','is_error':False})
"##,
    );
    verify_steering(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
}

async fn verify_steering(agent: impl ExecutionAdapter + 'static, request: ExecutionRequest) {
    use smaller_talk_application::{SteerCommand, SteerInput, SteerOutcome};
    let files = request.attachments.clone();
    let (events, mut receiver) = mpsc::unbounded_channel();
    let (_, responses) = mpsc::unbounded_channel();
    let (controls, control_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        agent
            .execute_controlled(request, events, responses, control_rx)
            .await
    });
    let id = Uuid::new_v4();
    let mut submitted = false;
    let mut accepted = false;
    let mut after = false;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
        .await
        .unwrap()
    {
        match event {
            ExecutionEvent::TextDelta(ref text) if text == "Before" && !submitted => {
                let (result, rx) = tokio::sync::oneshot::channel();
                controls
                    .send(SteerCommand {
                        input: SteerInput {
                            skills: Vec::new(),
                            id,
                            prompt: "Correction".into(),
                            attachments: files.clone(),
                        },
                        result,
                    })
                    .unwrap_or_else(|_| panic!("steering channel closed"));
                tokio::spawn(async move {
                    assert!(matches!(rx.await.unwrap(), SteerOutcome::Accepted));
                });
                submitted = true;
            }
            ExecutionEvent::InputAccepted(input) => {
                assert_eq!(input.id, id);
                accepted = true;
            }
            ExecutionEvent::TextDelta(text) if text == "After" => {
                assert!(accepted);
                after = true;
            }
            ExecutionEvent::TextSnapshot(text) if accepted => assert!(!text.contains("Before")),
            _ => {}
        }
    }
    task.await.unwrap().unwrap();
    assert!(submitted && accepted && after);
}

#[tokio::test]
async fn claude_reads_completion_and_disconnect_while_a_question_is_unanswered() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "claude-question-fixture",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda value:print(json.dumps(value),flush=True)
init=json.loads(sys.stdin.readline())
send({'type':'control_response','response':{'subtype':'success','request_id':init['request_id'],'response':{}}})
message=json.loads(sys.stdin.readline())
send({'type':'control_request','request_id':'question','request':{'subtype':'can_use_tool','tool_name':'AskUserQuestion','input':{'questions':[{'question':'Which color?'}]}}})
if 'disconnect' in message['message']['content'][0]['text']:
 sys.exit(1)
send({'type':'control_cancel_request','request_id':'question'})
send({'type':'assistant','message':{'id':'answer','content':[{'type':'text','text':'Continuing without the question'}]}})
send({'type':'result','is_error':False})
"##,
    );
    let agent = ClaudeAdapter::new(script);
    for disconnect in [false, true] {
        let mut input = request(temp.path(), Provider::Claude);
        if disconnect {
            input.prompt = "disconnect".into();
        }
        let (events, mut stream) = mpsc::unbounded_channel();
        let (_keep_answer_channel_open, responses) = mpsc::unbounded_channel();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            agent.execute_interactive(input, events, responses),
        )
        .await
        .expect("an unanswered question must not block Claude's output");
        assert_eq!(result.is_err(), disconnect);
        let mut observed = Vec::new();
        while let Ok(event) = stream.try_recv() {
            observed.push(event);
        }
        assert!(observed.iter().any(|event| matches!(
            event,
            ExecutionEvent::Interaction(Interaction { id, .. }) if id == "question"
        )));
        if !disconnect {
            assert!(observed.contains(&ExecutionEvent::InteractionResolved("question".into())));
        }
    }
}

#[tokio::test]
async fn codex_reconciles_a_prose_question_and_an_unanswered_native_request() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "codex-plan-recovery",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda value:print(json.dumps(value),flush=True)
thread='planning-thread'; turn='planning-turn'; halted=False
def notify(method, params):
 send({'method':method,'params':{'threadId':thread,**params}})
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':
  send({'id':r['id'],'result':{}})
 elif m=='thread/start':
  send({'id':r['id'],'result':{'thread':{'id':thread}}})
  notify('thread/status/changed', {'status':{'type':'idle'}})
 elif m=='turn/start':
  halted='native card' in r['params']['input'][0]['text']
  send({'id':r['id'],'result':{'turn':{'id':turn}}})
  notify('turn/started',{'turn':{'id':turn,'status':'inProgress'}})
  notify('item/agentMessage/delta',{'itemId':'answer','turnId':turn,'delta':'Which color works?'})
  if halted:
   send({'id':4,'method':'item/tool/requestUserInput','params':{'threadId':thread,'turnId':turn,'questions':[{'id':'old','question':'Old question?'}]}})
   send({'id':5,'method':'item/tool/requestUserInput','params':{'threadId':thread,'turnId':turn,'questions':[{'id':'new','question':'New question?'}]}})
   notify('serverRequest/resolved',{'requestId':4})
  notify('turn/completed',{'turn':{'id':'different-turn','status':'interrupted'}})
  notify('thread/status/changed',{'status':{'type':'idle'}})
 elif m=='thread/turns/list':
  assert r['params']['limit']==1 and r['params']['itemsView']=='notLoaded'
  send({'id':r['id'],'result':{'data':[{'id':turn,'status':'interrupted' if halted else 'completed'}]}})
"##,
    );
    let agent = CodexAdapter::new(script);
    for halted in [false, true] {
        let mut input = request(temp.path(), Provider::Codex);
        input.prompt = if halted {
            "native card"
        } else {
            "prose question"
        }
        .into();
        let (events, mut stream) = mpsc::unbounded_channel();
        let (_keep_channel_open, responses) = mpsc::unbounded_channel();
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            agent.execute_interactive(input, events, responses),
        )
        .await
        .expect("the provider's idle status must resolve the planning turn");
        if halted {
            assert!(result.unwrap_err().to_string().contains("interrupted"));
        } else {
            result.unwrap();
        }
        let mut observed = Vec::new();
        while let Ok(event) = stream.try_recv() {
            observed.push(event);
        }
        assert!(observed.contains(&ExecutionEvent::TextDelta("Which color works?".into())));
        let cards = observed
            .iter()
            .filter_map(|event| match event {
                ExecutionEvent::Interaction(request) => Some(request.id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        if halted {
            assert_eq!(cards, ["4", "5"]);
            assert!(observed.contains(&ExecutionEvent::InteractionResolved("4".into())));
        } else {
            assert!(cards.is_empty());
        }
    }
}

#[tokio::test]
async fn codex_offers_an_async_question_without_waiting_for_the_turn_to_end() {
    let temp = tempfile::tempdir().unwrap();
    // Frames recorded from Codex 0.172 in Chat mode: the question arrives as an async final
    // message, then Codex samples once more and closes with an empty final message.
    let script = executable(
        temp.path(),
        "codex-async-question",
        r##"#!/usr/bin/env python3
import json,sys,time
send=lambda value:print(json.dumps(value),flush=True)
thread='async-thread'; turn='async-turn'
def notify(method, params):
 send({'method':method,'params':{'threadId':thread,'turnId':turn,**params}})
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':
  send({'id':r['id'],'result':{}})
 elif m=='thread/start':
  send({'id':r['id'],'result':{'thread':{'id':thread}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':turn}}})
  notify('turn/started',{'turn':{'id':turn,'status':'inProgress'}})
  notify('item/completed',{'item':{'type':'agentMessage','id':'msg_progress','phase':'commentary','text':'The folder is empty.','delivery':None,'questions':None}})
  question={'type':'agentMessage','id':'call_question','phase':'final_answer','delivery':'async',
   'text':'Install now or keep this version?\n- Install the update now\n- Keep my working version',
   'questions':[{'title':'Install now or keep this version?','options':['Install the update now','Keep my working version']}]}
  notify('item/started',{'item':question})
  notify('item/completed',{'item':question})
  sys.stdout.flush(); time.sleep(0.4)
  closing={'type':'agentMessage','id':'msg_closing','phase':'final_answer','text':'','delivery':None,'questions':None}
  notify('item/started',{'item':closing})
  notify('item/completed',{'item':closing})
  notify('turn/completed',{'turn':{'id':turn,'status':'completed'}})
"##,
    );
    let agent = CodexAdapter::new(script);
    let mut input = request(temp.path(), Provider::Codex);
    input.settings.plan_mode = false;
    let (events, mut stream) = mpsc::unbounded_channel();
    // Nothing answers: an async question must not hold the turn open.
    let (_keep_channel_open, responses) = mpsc::unbounded_channel();
    let turn =
        tokio::spawn(async move { agent.execute_interactive(input, events, responses).await });

    let mut before_closing = Vec::new();
    let card = loop {
        let event = tokio::time::timeout(Duration::from_secs(5), stream.recv())
            .await
            .expect("the question is offered before the turn ends")
            .expect("events stay open");
        if let ExecutionEvent::Interaction(card) = event {
            break card;
        }
        before_closing.push(event);
    };
    assert!(
        !turn.is_finished(),
        "the card arrives while Codex is still working"
    );
    assert!(card.deferred);
    assert_eq!(card.id, "call_question");
    let InteractionKind::Questions(questions) = &card.kind else {
        panic!("expected questions, got {:?}", card.kind);
    };
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].prompt, "Install now or keep this version?");
    assert_eq!(
        questions[0].options,
        ["Install the update now", "Keep my working version"]
    );
    let question_text = &questions[0].prompt;
    assert!(
        before_closing.contains(&ExecutionEvent::TextSnapshot(format!(
            "The folder is empty.\n\n{question_text}"
        )))
    );

    tokio::time::timeout(Duration::from_secs(8), turn)
        .await
        .expect("the turn completes on its own")
        .unwrap()
        .unwrap();
    let mut after = Vec::new();
    while let Ok(event) = stream.try_recv() {
        after.push(event);
    }
    assert!(
        after.iter().all(|event| match event {
            ExecutionEvent::TextSnapshot(text) => !text.ends_with("\n\n"),
            ExecutionEvent::Interaction(_) => false,
            _ => true,
        }),
        "the empty closing message adds no text or second card: {after:?}"
    );
    assert!(
        after.contains(&ExecutionEvent::FinalAnswerText(question_text.clone())),
        "the question stays the final answer: {after:?}"
    );
}

/// A captured delegation, replayed by the fake CLIs below.
fn delegation_fixture(name: &str) -> String {
    format!(
        "{}/tests/fixtures/delegation/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// The reply as the chat shows it.
fn reply(events: &[ExecutionEvent]) -> String {
    let mut visible = String::new();
    for event in events {
        match event {
            ExecutionEvent::TextDelta(delta) => visible.push_str(delta),
            ExecutionEvent::TextSnapshot(snapshot) => visible.clone_from(snapshot),
            _ => {}
        }
    }
    visible
}

fn delegation_changes(events: &[ExecutionEvent]) -> Vec<DelegationChange> {
    events
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::DelegationChanged(change) => Some(change.clone()),
            _ => None,
        })
        .collect()
}

fn reports(changes: &[DelegationChange]) -> Vec<(String, String)> {
    changes
        .iter()
        .filter_map(|change| match change {
            DelegationChange::Finished {
                id,
                report: Some(report),
                ..
            } => Some((id.clone(), report.clone())),
            _ => None,
        })
        .collect()
}

/// A Claude CLI that answers its first message with the frames captured in `fixture`, all
/// written at once as Claude does (pausing after the turn's own `result`, as background runs
/// still take time), and any later message with a plain reply. Each start is counted in
/// `spawns`, so a test can tell whether a later turn reused the process.
fn replaying_claude(root: &std::path::Path, fixture: &str) -> (PathBuf, PathBuf) {
    let spawns = root.join("spawns");
    let script = executable(
        root,
        "claude-replay",
        &format!(
            r##"#!/usr/bin/env python3
import json,sys,time
open({spawns:?},'a').write('spawn\n')
send=lambda v:print(json.dumps(v),flush=True)
lines=open({fixture:?}).read().splitlines()
own=lambda v:v['type']=='user' and v.get('parent_tool_use_id') is None and isinstance(v['message']['content'],list) and v['message']['content'][0].get('type')=='text'
original=next((v.get('uuid') for v in map(json.loads,lines) if own(v)),None)
session=json.loads(lines[0])['session_id']
turn=0
for line in sys.stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({{'type':'control_response','response':{{'subtype':'success','request_id':'initialize','response':{{}}}}}})
 elif r.get('type')=='user':
  turn+=1
  if turn==1:
   results=0
   for line in lines:
    v=json.loads(line.replace(original,r['uuid']) if original else line)
    if own(v):v['uuid']=r['uuid']
    if v['type']=='command_lifecycle':v['command_uuid']=r['uuid']
    send(v)
    if v['type']=='result':
     results+=1
     if results==1:time.sleep(0.3)
  else:
   send({{'type':'system','subtype':'init','session_id':session}})
   send({{'type':'user','uuid':r['uuid'],'message':r['message'],'session_id':session}})
   send({{'type':'assistant','parent_tool_use_id':None,'message':{{'id':'next','content':[{{'type':'text','text':'Second turn'}}]}}}})
   send({{'type':'result','is_error':False,'result':'Second turn','session_id':session}})
"##,
            spawns = spawns.display().to_string(),
            fixture = delegation_fixture(fixture),
        ),
    );
    (script, spawns)
}

#[tokio::test]
async fn claude_foreground_run_reports_and_its_turn_ends_at_its_result() {
    let temp = tempfile::tempdir().unwrap();
    let (script, _) = replaying_claude(temp.path(), "claude-foreground.jsonl");
    let events = run(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    assert_eq!(
        reply(&events),
        "The subagent reported that hello.txt's first line is \"alpha line one.\""
    );
    let changes = delegation_changes(&events);
    let id = "toolu_016D5U6thvu1LgTCLugwbSva";
    assert!(changes.contains(&DelegationChange::ModelResolved {
        id: id.into(),
        model: "claude-haiku-5-5".into(),
    }));
    assert_eq!(
        reports(&changes),
        [(id.to_owned(), "alpha line one".to_owned())]
    );
}

#[tokio::test]
async fn claude_background_run_keeps_its_turn_open_until_the_follow_up_ends() {
    let temp = tempfile::tempdir().unwrap();
    let (script, spawns) = replaying_claude(temp.path(), "claude-background.jsonl");
    let agent = ClaudeAdapter::new(script);
    let first = request(temp.path(), Provider::Claude);
    let chat = first.chat_id;
    let events = run(agent.clone(), first).await;
    // The follow-up's words join the reply as a new paragraph; the subagent's never do.
    assert_eq!(
        reply(&events),
        "The background agent is running. I'll relay its report verbatim when it finishes.\
         \n\nalpha line one\ngamma line one\nDONE"
    );
    assert!(!reply(&events).contains("I'll read hello.txt and other.txt"));
    assert_eq!(
        reports(&delegation_changes(&events)),
        [(
            "toolu_01Q4L3nnvvYjXbovPH3uGAzi".to_owned(),
            "alpha line one\ngamma line one\nDONE".to_owned()
        )]
    );

    // The next turn reuses the process and reads only its own frames.
    let mut next = request(temp.path(), Provider::Claude);
    next.chat_id = chat;
    next.binding = Some(ExecutionBinding {
        instructions_fingerprint: None,
        adapter_key: "claude".into(),
        native_session_id: "55d1d137-bf99-4ddd-9b4d-608133a04f6e".into(),
    });
    let events = run(agent, next).await;
    assert_eq!(std::fs::read_to_string(spawns).unwrap(), "spawn\n");
    assert_eq!(reply(&events), "Second turn");
    assert!(delegation_changes(&events).is_empty());
}

#[tokio::test]
async fn claude_reads_one_follow_up_per_background_run() {
    let temp = tempfile::tempdir().unwrap();
    let (script, _) = replaying_claude(temp.path(), "claude-background-two.jsonl");
    let started = std::time::Instant::now();
    let events = run(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the last follow-up ends the turn without waiting for another"
    );
    let reply = reply(&events);
    assert!(
        reply.ends_with(
            "\n\nalpha line one\n\nThe other subagent (reading `other.txt`) hasn't reported yet.\
             \n\ngamma line one"
        ),
        "{reply:?}"
    );
    assert_eq!(
        reports(&delegation_changes(&events)),
        [
            (
                "toolu_01424EBptkYVkRfZ6zhjQQcb".to_owned(),
                "alpha line one".to_owned()
            ),
            (
                "toolu_01GBG3uYtpKfyfpQoLraPKjo".to_owned(),
                "gamma line one".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn codex_sub_agent_reports_without_joining_the_reply() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "codex-replay",
        &format!(
            r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
frames=[json.loads(l) for l in open({fixture:?})]
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({{'id':r['id'],'result':{{}}}})
 elif m=='thread/start':send({{'id':r['id'],'result':{{'thread':{{'id':'01a24752-6309-7ce0-b076-27e9ea7b33ce'}}}}}})
 elif m=='turn/start':
  send({{'id':r['id'],'result':{{'turn':{{'id':'01a24752-6612-71d0-82a8-e92d08fa4f22'}}}}}})
  for v in frames:send(v)
"##,
            fixture = delegation_fixture("codex-subagent.jsonl"),
        ),
    );
    let mut input = request(temp.path(), Provider::Codex);
    input.settings.plan_mode = false;
    let events = run(CodexAdapter::new(script), input).await;
    let reply = reply(&events);
    assert_eq!(
        reply,
        "I’ll ask one sub-agent to read the first line and wait for its report.\
         \n\nThe sub-agent reported “alpha line one.”"
    );
    let child = "01a24752-758a-7e60-8ed6-76c1cda45509";
    let changes = delegation_changes(&events);
    assert_eq!(
        changes[0],
        DelegationChange::Started {
            id: child.into(),
            label: "Read first line".into(),
            model: Some("gpt-6.2-sol".into()),
        }
    );
    assert!(changes.contains(&DelegationChange::Finished {
        id: child.into(),
        outcome: DelegationOutcome::Completed,
        report: Some("alpha line one".into()),
        usage: DelegationUsage {
            duration_ms: Some(7127),
            ..Default::default()
        },
    }));
    assert!(events.contains(&ExecutionEvent::FinalAnswerText(
        "The sub-agent reported “alpha line one.”".into()
    )));
}

/// Synthetic: a background run whose end Claude took into the turn itself, so no follow-up
/// turn comes. The turn must still end, after a short wait.
#[tokio::test]
async fn claude_ends_the_turn_when_an_owed_follow_up_never_starts() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "claude-no-follow-up",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
for line in sys.stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({'type':'control_response','response':{'subtype':'success','request_id':'initialize','response':{}}})
 elif r.get('type')=='user':
  send({'type':'system','subtype':'init','session_id':'native'})
  send({'type':'user','uuid':r['uuid'],'message':r['message'],'session_id':'native'})
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'m1','content':[{'type':'tool_use','id':'call','name':'Agent','input':{'description':'Look around','run_in_background':True}}]}})
  send({'type':'system','subtype':'task_started','task_id':'t','tool_use_id':'call','description':'Look around','is_backgrounded':True})
  send({'type':'system','subtype':'task_notification','task_id':'t','tool_use_id':'call','status':'completed','output_file':'/tmp/o','summary':'Found it','summary_is_report':True})
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'m2','content':[{'type':'text','text':'It found it.'}]}})
  send({'type':'result','is_error':False,'result':'It found it.','session_id':'native'})
"##,
    );
    let started = std::time::Instant::now();
    let events = run(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    let waited = started.elapsed();
    assert!(
        (Duration::from_secs(4)..Duration::from_secs(12)).contains(&waited),
        "{waited:?}"
    );
    assert_eq!(reply(&events), "It found it.");
    assert_eq!(
        reports(&delegation_changes(&events)),
        [("call".to_owned(), "Found it".to_owned())]
    );
}

/// As captured with an unknown agent type: the call fails at once and no run ever starts.
/// The run ends as failed with Claude's error, and the turn ends at its own result.
#[tokio::test]
async fn claude_ends_a_call_that_launched_no_run_as_failed() {
    let temp = tempfile::tempdir().unwrap();
    let (script, _) = replaying_claude(temp.path(), "claude-agent-failed.jsonl");
    let started = std::time::Instant::now();
    let events = run(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(reply(&events).starts_with("The Agent call failed"));
    let id = "toolu_01JsX58kRTEwYGHA1SjBTCtj";
    let changes = delegation_changes(&events);
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(matches!(&changes[0], DelegationChange::Started { id: started, .. } if started == id));
    assert!(matches!(
        &changes[1],
        DelegationChange::Finished {
            id: ended,
            outcome: DelegationOutcome::Failed,
            report: Some(report),
            ..
        } if ended == id && report.starts_with("Agent type 'no-such-agent-type' not found.")
    ));
}

/// A Claude CLI replaying `claude-steer-background.jsonl`. It sends the frames before
/// `pause`, waits for the message the user writes, then sends the rest with `queued` (the
/// lines of the message's own turn) moved to just after `pause`, or to the end when `last`.
fn steered_claude(root: &std::path::Path, pause: usize, last: bool) -> PathBuf {
    executable(
        root,
        "claude-steer-background",
        &format!(
            r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
frames=[json.loads(l) for l in open({fixture:?})]
first=frames[0]['command_uuid']
steer=next(v['command_uuid'] for v in frames if v.get('command_uuid') not in (None,first))
replays=[v for v in frames if v['type']=='user' and v.get('parent_tool_use_id') is None and v['message']['content'][0].get('type')=='text']
replays[0]['uuid']=first;replays[1]['uuid']=steer
own=[i for i,v in enumerate(frames) if v.get('command_uuid')==steer]
turn=list(range(own[0],own[-1]+1))
rest=[i for i in range(len(frames)) if i not in turn]
before=[i for i in rest if i<{pause}]
after=([] if {last} else turn)+[i for i in rest if i>={pause}]+(turn if {last} else [])
stdin=iter(sys.stdin)
for line in stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({{'type':'control_response','response':{{'subtype':'success','request_id':'initialize','response':{{}}}}}})
 elif r.get('type')=='user':mine=r['uuid'];break
written=None
for i in before+[None]+after:
 if i is None:written=json.loads(next(stdin))['uuid'];continue
 v=frames[i]
 for old,new in ((first,mine),(steer,written)):
  if v.get('command_uuid')==old:v['command_uuid']=new
  if v['type']=='user' and v.get('uuid')==old:v['uuid']=new
 send(v)
"##,
            fixture = delegation_fixture("claude-steer-background.jsonl"),
            last = if last { "True" } else { "False" },
        ),
    )
}

/// Runs a turn against `script`, writing a message when `now` first holds for the events seen
/// and the next one. Returns the events, the message's id and how long the turn took.
async fn steer_when(
    root: &std::path::Path,
    script: PathBuf,
    now: impl Fn(&[ExecutionEvent], &ExecutionEvent) -> bool,
) -> (Vec<ExecutionEvent>, Uuid, Duration) {
    use smaller_talk_application::{SteerCommand, SteerInput, SteerOutcome};
    let agent = ClaudeAdapter::new(script);
    let mut first = request(root, Provider::Claude);
    first.attachments.clear();
    let (events, mut receiver) = mpsc::unbounded_channel();
    let (_, responses) = mpsc::unbounded_channel();
    let (controls, control_rx) = mpsc::unbounded_channel();
    let started = std::time::Instant::now();
    let task = tokio::spawn(async move {
        agent
            .execute_controlled(first, events, responses, control_rx)
            .await
    });
    let id = Uuid::new_v4();
    let mut seen = Vec::new();
    let mut submitted = false;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
        .await
        .unwrap()
    {
        if !submitted && now(&seen, &event) {
            let (result, rx) = tokio::sync::oneshot::channel();
            controls
                .send(SteerCommand {
                    input: SteerInput {
                        skills: Vec::new(),
                        id,
                        prompt: "While that runs: what is 2 plus 2?".into(),
                        attachments: Vec::new(),
                    },
                    result,
                })
                .unwrap_or_else(|_| panic!("steering channel closed"));
            tokio::spawn(async move {
                assert!(matches!(rx.await.unwrap(), SteerOutcome::Accepted));
            });
            submitted = true;
        }
        seen.push(event);
    }
    task.await.unwrap().unwrap();
    assert!(submitted);
    (seen, id, started.elapsed())
}

/// The reply shown from the moment the message `id` was acknowledged.
fn reply_after(events: &[ExecutionEvent], id: Uuid) -> String {
    let accepted = events
        .iter()
        .position(|event| matches!(event, ExecutionEvent::InputAccepted(input) if input.id == id))
        .expect("the message is acknowledged");
    reply(&events[accepted..])
}

const STEERED_RUN: &str = "toolu_0129NwVZVrkmt1CJY3tVCk6n";

/// As captured: a message written after the turn's result, while a background run goes, gets
/// a turn of its own (with its own command lifecycle) before the run's follow-ups, and the
/// run wakes again for its own shell work after an interim report. The message's result is
/// its own, the follow-ups are read as follow-ups, and the turn ends at the last one.
#[tokio::test]
async fn claude_steering_while_a_background_run_goes_keeps_the_accounting() {
    let temp = tempfile::tempdir().unwrap();
    // Line 32 is the first after the turn's result.
    let script = steered_claude(temp.path(), 31, false);
    let (events, id, took) = steer_when(temp.path(), script, |seen, event| {
        // The result is read and the turn waits for its run.
        *event == ExecutionEvent::Activity(Activity::Working) && reply(seen).ends_with("verbatim.")
    })
    .await;
    assert!(took < Duration::from_secs(4), "{took:?}");
    // The message's answer starts its own reply; each follow-up joins it as a paragraph.
    let after = reply_after(&events, id);
    assert!(
        after.starts_with("4\n\nThe subagent's report is interim."),
        "{after:?}"
    );
    assert!(
        after.ends_with("\n\nThe subagent finished. Its report, verbatim:\n\n> alpha line one"),
        "{after:?}"
    );
    assert_eq!(
        reports(&delegation_changes(&events)),
        [(STEERED_RUN.to_owned(), "alpha line one".to_owned())]
    );
}

/// Synthetic order built from the same capture: the message is written during the first
/// follow-up and Claude answers it only after the last one. The follow-ups' results answer
/// no message, so the turn reads on to the message's own result.
#[tokio::test]
async fn claude_follow_up_results_do_not_answer_a_message_still_queued() {
    let temp = tempfile::tempdir().unwrap();
    // Line 81 is the follow-up's second text delta.
    let script = steered_claude(temp.path(), 80, true);
    let (events, id, took) = steer_when(temp.path(), script, |_, event| {
        *event == ExecutionEvent::TextDelta("The sub".into())
    })
    .await;
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert_eq!(reply_after(&events, id), "4");
    let position = |wanted: &ExecutionEvent| events.iter().position(|event| event == wanted);
    assert!(
        position(&ExecutionEvent::TextDelta("pha line one".into()))
            < events
                .iter()
                .position(|event| matches!(event, ExecutionEvent::InputAccepted(_))),
        "the last follow-up is read before the message's turn"
    );
    assert_eq!(
        reports(&delegation_changes(&events)),
        [(STEERED_RUN.to_owned(), "alpha line one".to_owned())]
    );
}

/// Shaped on a capture: a message written while the turn is still working joins that turn,
/// and one result answers both. The turn must end there, not wait for a second result.
#[tokio::test]
async fn claude_steering_mid_turn_is_answered_by_the_same_result() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "claude-steer-mid-turn",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda v:print(json.dumps(v),flush=True)
life=lambda u,s:send({'type':'command_lifecycle','command_uuid':u,'state':s,'session_id':'native'})
first=None
for line in sys.stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({'type':'control_response','response':{'subtype':'success','request_id':'initialize','response':{}}})
 elif r.get('type')=='user' and first is None:
  first=r['uuid']
  life(first,'queued');life(first,'started')
  send({'type':'system','subtype':'init','session_id':'native'})
  send({'type':'user','uuid':first,'message':r['message'],'session_id':'native'})
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'before','content':[{'type':'text','text':'Before'}]}})
 elif r.get('type')=='user':
  life(r['uuid'],'queued')
  send({'type':'user','uuid':r['uuid'],'message':r['message'],'session_id':'native','isReplay':True})
  life(r['uuid'],'started')
  send({'type':'assistant','parent_tool_use_id':None,'message':{'id':'after','content':[{'type':'text','text':'After'}]}})
  life(r['uuid'],'completed')
  send({'type':'result','is_error':False,'result':'After','session_id':'native'})
  life(first,'completed')
"##,
    );
    let started = std::time::Instant::now();
    verify_steering(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(4));
}

/// As captured: both background runs ended before the turn's own result. Claude owes a
/// follow-up for each end; the first ends at once with nothing to do and the second relays
/// both reports. The turn must read both, so the next turn starts clean.
#[tokio::test]
async fn claude_reads_a_follow_up_for_each_end_before_the_result() {
    let temp = tempfile::tempdir().unwrap();
    let (script, _) = replaying_claude(temp.path(), "claude-background-ends-before-result.jsonl");
    let agent = ClaudeAdapter::new(script);
    let first = request(temp.path(), Provider::Claude);
    let chat = first.chat_id;
    let started = std::time::Instant::now();
    let events = run(agent.clone(), first).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    let shown = reply(&events);
    assert!(
        shown.ends_with(
            "\n\nBoth reports are in:\n\n- **hello.txt:** `alpha line one`\n- **other.txt:** `gamma line one`"
        ),
        "{shown:?}"
    );
    let mut next = request(temp.path(), Provider::Claude);
    next.chat_id = chat;
    next.binding = Some(ExecutionBinding {
        instructions_fingerprint: None,
        adapter_key: "claude".into(),
        native_session_id: "1531d9ac-3f3c-4e58-8872-af050e55a4be".into(),
    });
    assert_eq!(reply(&run(agent, next).await), "Second turn");
}

/// As captured: ends taken into the running turn get no follow-up, so the turn ends at its
/// own result without waiting.
#[tokio::test]
async fn claude_ends_at_once_when_the_turn_took_its_runs_ends_in() {
    let temp = tempfile::tempdir().unwrap();
    let (script, _) = replaying_claude(temp.path(), "claude-background-taken-in.jsonl");
    let started = std::time::Instant::now();
    let events = run(
        ClaudeAdapter::new(script),
        request(temp.path(), Provider::Claude),
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(reply(&events).starts_with("Both reports have arrived"));
    assert_eq!(reports(&delegation_changes(&events)).len(), 2);
}

/// A Claude CLI that answers each message, then, once parked, writes a follow-up turn of its
/// own that no turn of the app is reading. With `lifecycle`, it reports its messages' command
/// lifecycles and says which messages a result answered, as Claude 2.1.333 does.
fn claude_with_a_late_follow_up(root: &std::path::Path, lifecycle: bool) -> PathBuf {
    executable(
        root,
        "claude-late-follow-up",
        &format!(
            r##"#!/usr/bin/env python3
import json,sys,threading,time
send=lambda v:print(json.dumps(v),flush=True)
lifecycle={lifecycle}
turn=0
def life(u,s):
 if lifecycle:send({{'type':'command_lifecycle','command_uuid':u,'state':s,'session_id':'native'}})
def late():
 time.sleep(0.2)
 send({{'type':'system','subtype':'init','session_id':'native'}})
 send({{'type':'assistant','parent_tool_use_id':None,'message':{{'id':'late','content':[{{'type':'text','text':'Stale follow-up'}}]}}}})
 send({{'type':'result','is_error':False,'result':'Stale follow-up','session_id':'native','origin':{{'kind':'task-notification'}}}})
for line in sys.stdin:
 r=json.loads(line)
 if r.get('type')=='control_request':send({{'type':'control_response','response':{{'subtype':'success','request_id':'initialize','response':{{}}}}}})
 elif r.get('type')=='user':
  turn+=1
  answer='First answer' if turn==1 else 'Fresh answer'
  life(r['uuid'],'queued');life(r['uuid'],'started')
  send({{'type':'system','subtype':'init','session_id':'native'}})
  send({{'type':'user','uuid':r['uuid'],'message':r['message'],'session_id':'native','isReplay':True}})
  send({{'type':'assistant','parent_tool_use_id':None,'message':{{'id':'m%d'%turn,'content':[{{'type':'text','text':answer}}]}}}})
  done={{'type':'result','is_error':False,'result':answer,'session_id':'native'}}
  if lifecycle:done['user_message_uuids']=[r['uuid']]
  send(done)
  life(r['uuid'],'completed')
  if turn==1:threading.Thread(target=late).start()
"##,
            lifecycle = if lifecycle { "True" } else { "False" },
        ),
    )
}

async fn verify_no_stale_reply(lifecycle: bool) {
    let temp = tempfile::tempdir().unwrap();
    let agent = ClaudeAdapter::new(claude_with_a_late_follow_up(temp.path(), lifecycle));
    let first = request(temp.path(), Provider::Claude);
    let chat = first.chat_id;
    assert_eq!(reply(&run(agent.clone(), first).await), "First answer");
    // The parked process writes its follow-up meanwhile.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let mut next = request(temp.path(), Provider::Claude);
    next.chat_id = chat;
    next.binding = Some(ExecutionBinding {
        instructions_fingerprint: None,
        adapter_key: "claude".into(),
        native_session_id: "native".into(),
    });
    let events = run(agent, next).await;
    assert_eq!(reply(&events), "Fresh answer");
    assert!(!events.iter().any(|event| matches!(
        event,
        ExecutionEvent::FinalAnswerText(text) if text.contains("Stale")
    )));
}

/// A parked process's follow-up, written after its turn ended, is not the next turn's reply.
#[tokio::test]
async fn claude_skips_frames_written_before_the_turn_was_acknowledged() {
    verify_no_stale_reply(true).await;
}

/// The same with an older CLI that reports no command lifecycles: the replayed message is
/// the acknowledgement.
#[tokio::test]
async fn claude_skips_earlier_frames_without_command_lifecycles() {
    verify_no_stale_reply(false).await;
}

/// Answer each interaction with `approve`, returning the events and the turn's result.
async fn run_answering(
    agent: impl ExecutionAdapter + 'static,
    request: ExecutionRequest,
    approve: bool,
) -> (
    Vec<ExecutionEvent>,
    Result<(), smaller_talk_application::ExecutionError>,
) {
    let (events, mut stream) = mpsc::unbounded_channel();
    let (answers, receiver) = mpsc::unbounded_channel();
    let task =
        tokio::spawn(async move { agent.execute_interactive(request, events, receiver).await });
    let mut observed = vec![];
    while let Some(event) = tokio::time::timeout(Duration::from_secs(15), stream.recv())
        .await
        .unwrap()
    {
        if let ExecutionEvent::Interaction(interaction) = &event {
            answers
                .send(InteractionResponse {
                    id: interaction.id.clone(),
                    approved: approve,
                    ..Default::default()
                })
                .unwrap();
        }
        observed.push(event);
    }
    (observed, task.await.unwrap())
}

fn linked_request(
    root: &std::path::Path,
    provider: Provider,
    mode: PermissionMode,
) -> ExecutionRequest {
    let mut request = request(root, provider);
    request.settings.plan_mode = false;
    request.settings.permissions.insert(provider, mode);
    request.attachments.clear();
    request.linked_chats = Some(smaller_talk_application::LinkedChatsEndpoint {
        url: "http://127.0.0.1:9/mcp".into(),
        token: "chat-token".into(),
    });
    request
}

fn approvals(events: &[ExecutionEvent]) -> Vec<&ApprovalPresentation> {
    events
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::Interaction(Interaction {
                kind: InteractionKind::Approval(approval),
                ..
            }) => Some(approval),
            _ => None,
        })
        .collect()
}

const CODEX_MCP_FIXTURE: &str = r##"#!/usr/bin/env python3
import json,os,sys
send=lambda value:print(json.dumps(value),flush=True)
read=lambda:json.loads(sys.stdin.readline())
decision=sys.argv[0].rsplit('-',1)[-1]
def approval(id,server,tool,params):
 send({'id':id,'method':'mcpServer/elicitation/request','params':{'threadId':'thread','turnId':'turn','serverName':server,'mode':'form','message':'Allow '+tool+'?','requestedSchema':{'type':'object','properties':{}},'_meta':{'codex_approval_kind':'mcp_tool_call','tool_name':tool,'tool_params':params,'persist':['session','always']}}})
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({'id':r['id'],'result':{}})
 elif m=='thread/start':
  servers=r['params']['config']['mcp_servers'];[ours]=servers.keys()
  assert r['params']['config']['tools']=={'update_plan':{'enabled':True}}
  assert servers[ours]=={'url':'http://127.0.0.1:9/mcp','bearer_token_env_var':'SMALLER_TALK_CHATS_TOKEN','tool_timeout_sec':960},servers
  assert os.environ['SMALLER_TALK_CHATS_TOKEN']=='chat-token'
  send({'id':r['id'],'result':{'thread':{'id':'thread'}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':'turn'}}})
  approval('user',"someone's server",'lookup',{'query':'weather'})
  a=read();assert a=={'id':'user','result':{'action':decision}},a
  approval('read',ours,'list_linked_chats',{})
  a=read();assert a=={'id':'read','result':{'action':'accept'}},a
  approval('history',ours,'read_chat_history',{'chat_id':'x'})
  a=read();assert a=={'id':'history','result':{'action':'accept'}},a
  approval('start',ours,'start_chat',{'brief':'Write a haiku','title':'Haiku'})
  a=read();assert a['result']=={'action':decision},a
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','delta':'Done'}})
  send({'method':'turn/completed','params':{'threadId':'thread','turn':{'status':'completed'}}})
"##;

#[tokio::test]
async fn codex_mcp_tool_approvals_become_cards_and_answer_with_the_action_alone() {
    let temp = tempfile::tempdir().unwrap();
    for (approve, decision) in [(true, "accept"), (false, "decline")] {
        let script = executable(
            temp.path(),
            &format!("codex-mcp-{decision}"),
            CODEX_MCP_FIXTURE,
        );
        let (events, result) = run_answering(
            CodexAdapter::new(script),
            linked_request(temp.path(), Provider::Codex, PermissionMode::Supervised),
            approve,
        )
        .await;
        result.unwrap();
        // The user's server and start_chat ask; the read-only linked-chat tool does not.
        let cards = approvals(&events);
        assert_eq!(cards.len(), 2, "{events:?}");
        assert_eq!(cards[0].action, ApprovalAction::Tool);
        assert_eq!(cards[0].fields[0].value, "lookup from someone's server");
        assert!(cards[0].fields.iter().any(|f| f.value == "weather"));
        assert_eq!(cards[0].explanation.as_deref(), Some("Allow lookup?"));
        assert!(cards[1].fields[0].value.starts_with("start_chat from "));
    }
}

#[tokio::test]
async fn codex_starts_chats_without_asking_in_auto_and_full_access() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(temp.path(), "codex-auto-accept", CODEX_MCP_FIXTURE);
    for mode in [PermissionMode::Auto, PermissionMode::FullAccess] {
        let (events, result) = run_answering(
            CodexAdapter::new(script.clone()),
            linked_request(temp.path(), Provider::Codex, mode),
            true,
        )
        .await;
        result.unwrap();
        assert_eq!(
            approvals(&events).len(),
            1,
            "only the user's own server asks"
        );
    }
}

// MCP elicitations, with synthetic servers only. Each case is the frame the provider sends and
// the exact frame it must get back. The fake provider then streams text and completes the turn.

const CODEX_ELICITING: &str = r##"#!/usr/bin/env python3
import json,os,sys
send=lambda value:print(json.dumps(value),flush=True)
read=lambda:json.loads(sys.stdin.readline())
spec=json.load(open(os.path.join(os.path.dirname(sys.argv[0]),'cases.json')))
for line in sys.stdin:
 r=json.loads(line);m=r.get('method')
 if m=='initialize':send({'id':r['id'],'result':{}})
 elif m=='thread/start':send({'id':r['id'],'result':{'thread':{'id':'thread'}}})
 elif m=='turn/start':
  send({'id':r['id'],'result':{'turn':{'id':'turn'}}})
  if spec['batch']:
   for c in spec['cases']:send(c['wire'])
  for c in spec['cases']:
   if not spec['batch']:send(c['wire'])
   if 'expect' in c:
    a=read();assert a==c['expect'],a
   if 'after' in c:send(c['after'])
  send({'method':'item/agentMessage/delta','params':{'threadId':'thread','delta':'Done'}})
  send({'method':'turn/completed','params':{'threadId':'thread','turn':{'status':spec['status']}}})
"##;

const CLAUDE_ELICITING: &str = r##"#!/usr/bin/env python3
import json,os,sys
send=lambda value:print(json.dumps(value),flush=True)
read=lambda:json.loads(sys.stdin.readline())
spec=json.load(open(os.path.join(os.path.dirname(sys.argv[0]),'cases.json')))
for line in sys.stdin:
 r=json.loads(line)
 if r['type']=='control_request':
  send({'type':'control_response','response':{'subtype':'success','request_id':r['request_id'],'response':{}}})
 elif r['type']=='user':
  send({'type':'system','subtype':'init','session_id':'native-claude'})
  if spec['batch']:
   for c in spec['cases']:send(c['wire'])
  for c in spec['cases']:
   if not spec['batch']:send(c['wire'])
   if 'expect' in c:
    a=read();assert a==c['expect'],a
   if 'after' in c:send(c['after'])
  send({'type':'assistant','message':{'id':'answer','content':[{'type':'text','text':'Done'}]}})
  send({'type':'result','is_error':spec['status']!='completed','result':'tool failed'})
"##;

const ZONES_SCHEMA: &str = r#"{
  "type": "object",
  "required": ["zone", "count", "preview", "regions"],
  "properties": {
    "zone": {"type":"string","oneOf":[{"const":"z1","title":"Example"},{"const":"z2","title":"Test"}]},
    "count": {"type":"integer","minimum":0,"maximum":10},
    "preview": {"type":"boolean"},
    "regions": {"type":"array","items":{"type":"string","enum":["east","west"]},"minItems":1},
    "note": {"type":"string","maxLength":40}
  }
}"#;

const OPERATION_SCHEMA: &str = r#"{"type":"object","required":["operation"],"properties":{"operation":{"type":"string","oneOf":[{"const":"purge","title":"Purge cache"},{"const":"keep","title":"Keep cache"}]}}}"#;

#[derive(Clone, Copy)]
enum Wire {
    Codex,
    Claude,
}

const BOTH: [Wire; 2] = [Wire::Codex, Wire::Claude];

/// One request and the inner reply it must get. Without one, the request goes unanswered.
fn elicitation(
    wire: Wire,
    id: u64,
    fields: serde_json::Value,
    expect: Option<serde_json::Value>,
) -> serde_json::Value {
    use serde_json::json;
    let merge = |mut base: serde_json::Value| {
        base.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        base
    };
    let (frame, reply) = match wire {
        Wire::Codex => (
            json!({"id":id,"method":"mcpServer/elicitation/request","params":merge(
                json!({"threadId":"thread","serverName":"Example server","message":"Please continue"}))}),
            expect.map(|result| json!({"id":id,"result":result})),
        ),
        Wire::Claude => (
            json!({"type":"control_request","request_id":format!("r{id}"),"request":merge(
                json!({"subtype":"elicitation","mcp_server_name":"Example server","message":"Please continue"}))}),
            expect.map(|result| {
                json!({"type":"control_response","response":{"subtype":"success","request_id":format!("r{id}"),"response":result}})
            }),
        ),
    };
    let mut case = json!({ "wire": frame });
    if let Some(reply) = reply {
        case["expect"] = reply;
    }
    case
}

fn form_fields(wire: Wire, schema: &str) -> serde_json::Value {
    let schema: serde_json::Value = serde_json::from_str(schema).unwrap();
    match wire {
        Wire::Codex => serde_json::json!({"mode":"form","requestedSchema":schema}),
        Wire::Claude => serde_json::json!({"mode":"form","requested_schema":schema}),
    }
}

fn url_fields(wire: Wire, url: &str) -> serde_json::Value {
    match wire {
        Wire::Codex => serde_json::json!({"mode":"url","url":url,"elicitationId":"e1"}),
        Wire::Claude => serde_json::json!({"mode":"url","url":url,"elicitation_id":"e1"}),
    }
}

/// How the user answers each card the app shows. A form is filled with the standard choices.
#[derive(Clone, Copy)]
enum Choose {
    Accept,
    Decline,
    Cancel,
    Nothing,
}

fn answer(interaction: &Interaction, choose: Choose) -> Option<InteractionResponse> {
    let reply = match (choose, &interaction.kind) {
        (Choose::Nothing, _) => return None,
        (Choose::Decline, _) => ElicitationReply::Decline,
        (Choose::Cancel, _) => ElicitationReply::Cancel,
        (Choose::Accept, InteractionKind::OpenLink(_)) => ElicitationReply::Accept(None),
        (Choose::Accept, InteractionKind::Form(form)) => {
            let held = form
                .fields
                .iter()
                .filter_map(|field| {
                    let value = match field.key.as_str() {
                        "zone" => "z1",
                        "count" => "0",
                        "preview" => "false",
                        "regions" => "east",
                        "operation" => "purge",
                        _ => return None,
                    };
                    Some((field.key.clone(), vec![value.to_owned()]))
                })
                .collect();
            ElicitationReply::Accept(Some(form.collect(&held).expect("a valid form")))
        }
        (Choose::Accept, _) => return None,
    };
    Some(InteractionResponse {
        id: interaction.id.clone(),
        elicitation: Some(reply),
        ..Default::default()
    })
}

async fn elicit(
    wire: Wire,
    cases: Vec<serde_json::Value>,
    batch: bool,
    choose: Choose,
    status: &str,
) -> (
    Vec<ExecutionEvent>,
    Result<(), smaller_talk_application::ExecutionError>,
) {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("cases.json"),
        serde_json::json!({"cases":cases,"batch":batch,"status":status}).to_string(),
    )
    .unwrap();
    let mut request = request(
        temp.path(),
        match wire {
            Wire::Codex => Provider::Codex,
            Wire::Claude => Provider::Claude,
        },
    );
    request.attachments.clear();
    request.settings.plan_mode = false;
    let (events, mut stream) = mpsc::unbounded_channel();
    let (answers, receiver) = mpsc::unbounded_channel();
    let task = match wire {
        Wire::Codex => {
            let agent =
                CodexAdapter::new(executable(temp.path(), "codex-eliciting", CODEX_ELICITING));
            tokio::spawn(async move { agent.execute_interactive(request, events, receiver).await })
        }
        Wire::Claude => {
            let agent = ClaudeAdapter::new(executable(
                temp.path(),
                "claude-eliciting",
                CLAUDE_ELICITING,
            ));
            tokio::spawn(async move { agent.execute_interactive(request, events, receiver).await })
        }
    };
    let mut observed = vec![];
    while let Some(event) = tokio::time::timeout(Duration::from_secs(15), stream.recv())
        .await
        .unwrap()
    {
        if let ExecutionEvent::Interaction(interaction) = &event
            && let Some(response) = answer(interaction, choose)
        {
            answers.send(response).unwrap();
        }
        observed.push(event);
    }
    (observed, task.await.unwrap())
}

fn cards(events: &[ExecutionEvent]) -> Vec<&Interaction> {
    events
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::Interaction(interaction) => Some(interaction),
            _ => None,
        })
        .collect()
}

fn notices(events: &[ExecutionEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::Notice(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_browser_request_is_answered_with_the_action_alone_and_the_turn_continues() {
    use serde_json::json;
    for wire in BOTH {
        let url = url_fields(wire, "https://example.com:8443/connect");
        let (events, result) = elicit(
            wire,
            vec![elicitation(wire, 7, url, Some(json!({"action":"accept"})))],
            false,
            Choose::Accept,
            "completed",
        )
        .await;
        result.unwrap();
        let shown = cards(&events);
        assert_eq!(shown.len(), 1);
        let InteractionKind::OpenLink(link) = &shown[0].kind else {
            panic!("a browser card");
        };
        assert_eq!(
            (link.server.as_str(), link.host.as_str()),
            ("Example server", "example.com:8443")
        );
        assert_eq!(link.elicitation_id.as_deref(), Some("e1"));
        assert_eq!(reply(&events), "Done");
        assert!(notices(&events).is_empty());
    }
}

#[tokio::test]
async fn forms_decline_and_cancel_reply_with_their_own_action() {
    use serde_json::json;
    for wire in BOTH {
        let accepted = json!({"action":"accept","content":{"zone":"z1","count":0,"preview":false,"regions":["east"]}});
        for (choose, expected) in [
            (Choose::Accept, accepted),
            (Choose::Decline, json!({"action":"decline"})),
            (Choose::Cancel, json!({"action":"cancel"})),
        ] {
            let form = form_fields(wire, ZONES_SCHEMA);
            let (events, result) = elicit(
                wire,
                vec![elicitation(wire, 3, form, Some(expected))],
                false,
                choose,
                "completed",
            )
            .await;
            result.unwrap();
            assert_eq!(reply(&events), "Done");
        }
    }
}

#[tokio::test]
async fn one_required_choice_is_answered_by_its_original_value() {
    use serde_json::json;
    for wire in BOTH {
        let form = form_fields(wire, OPERATION_SCHEMA);
        let (events, result) = elicit(
            wire,
            vec![elicitation(
                wire,
                4,
                form,
                Some(json!({"action":"accept","content":{"operation":"purge"}})),
            )],
            false,
            Choose::Accept,
            "completed",
        )
        .await;
        result.unwrap();
        let InteractionKind::Form(form) = &cards(&events)[0].kind else {
            panic!("a form");
        };
        assert!(form.action_field().is_some());
    }
}

#[tokio::test]
async fn unsupported_or_unsafe_requests_are_cancelled_once_without_a_card() {
    use serde_json::json;
    for wire in BOTH {
        let cancelled = || Some(json!({"action":"cancel"}));
        let bad_forms = [
            r#"{"type":"object","properties":{"a":{"type":"object"}}}"#,
            r#"{"type":"object","properties":{"password":{"type":"string"}}}"#,
            r#"{"type":"object","properties":{"value":{"type":"string","description":"Enter your API key"}}}"#,
            r#"{"type":"object","required":["ghost"],"properties":{"a":{"type":"string"}}}"#,
        ];
        let mut cases = vec![
            elicitation(
                wire,
                1,
                url_fields(wire, "http://example.com/"),
                cancelled(),
            ),
            elicitation(
                wire,
                2,
                url_fields(wire, "https://user:pw@example.com/"),
                cancelled(),
            ),
            elicitation(wire, 5, json!({"mode":"openai/form"}), cancelled()),
            elicitation(wire, 6, json!({"mode":5}), cancelled()),
        ];
        for (index, schema) in bad_forms.into_iter().enumerate() {
            cases.push(elicitation(
                wire,
                10 + index as u64,
                form_fields(wire, schema),
                cancelled(),
            ));
        }
        let (events, result) = elicit(wire, cases, false, Choose::Accept, "completed").await;
        result.unwrap();
        assert!(cards(&events).is_empty(), "{events:?}");
        assert_eq!(notices(&events).len(), 8);
        assert!(
            notices(&events)
                .iter()
                .all(|note| !note.contains("example.com") && !note.contains("pw")),
            "{:?}",
            notices(&events)
        );
        assert_eq!(reply(&events), "Done");
    }
}

#[tokio::test]
async fn queued_requests_are_answered_in_order_and_a_withdrawn_one_gets_no_reply() {
    use serde_json::json;
    for wire in BOTH {
        let first = elicitation(
            wire,
            1,
            url_fields(wire, "https://example.com/a"),
            Some(json!({"action":"accept"})),
        );
        let second = elicitation(
            wire,
            2,
            form_fields(wire, OPERATION_SCHEMA),
            Some(json!({"action":"accept","content":{"operation":"purge"}})),
        );
        let (events, result) =
            elicit(wire, vec![first, second], true, Choose::Accept, "completed").await;
        result.unwrap();
        assert_eq!(cards(&events).len(), 2);

        // The server withdraws a card the user never answered.
        let mut withdrawn = elicitation(wire, 9, url_fields(wire, "https://example.com/b"), None);
        withdrawn["after"] = match wire {
            Wire::Codex => {
                json!({"method":"serverRequest/resolved","params":{"threadId":"thread","requestId":9}})
            }
            Wire::Claude => json!({"type":"control_cancel_request","request_id":"r9"}),
        };
        let (events, result) =
            elicit(wire, vec![withdrawn], false, Choose::Nothing, "completed").await;
        result.unwrap();
        let id = &cards(&events)[0].id;
        assert!(
            events.iter().any(
                |event| matches!(event, ExecutionEvent::InteractionResolved(done) if done == id)
            ),
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn a_tool_failure_after_the_reply_still_fails_the_turn() {
    use serde_json::json;
    for wire in BOTH {
        let (events, result) = elicit(
            wire,
            vec![elicitation(
                wire,
                7,
                url_fields(wire, "https://example.com/"),
                Some(json!({"action":"accept"})),
            )],
            false,
            Choose::Accept,
            "failed",
        )
        .await;
        let error = result.unwrap_err().to_string();
        assert!(error.contains("failed"), "{error}");
        assert_eq!(reply(&events), "Done");
    }
}

#[tokio::test]
async fn claude_receives_the_server_and_asks_only_to_start_a_chat() {
    let temp = tempfile::tempdir().unwrap();
    let script = executable(
        temp.path(),
        "claude-linked-chats",
        r##"#!/usr/bin/env python3
import json,sys
send=lambda value:print(json.dumps(value),flush=True)
read=lambda:json.loads(sys.stdin.readline())
config=json.loads(sys.argv[sys.argv.index('--mcp-config')+1])['mcpServers']
[ours]=config.keys()
import os
assert config[ours]=={'type':'http','url':'http://127.0.0.1:9/mcp','headers':{'Authorization':'Bearer ${SMALLER_TALK_CHATS_TOKEN}'},'timeout':960000},config
assert os.environ['SMALLER_TALK_CHATS_TOKEN']=='chat-token'
assert 'chat-token' not in ' '.join(sys.argv)
for line in sys.stdin:
 r=json.loads(line)
 if r['type']=='control_request':
  send({'type':'control_response','response':{'subtype':'success','request_id':r['request_id'],'response':{}}})
 elif r['type']=='user':
  send({'type':'system','subtype':'init','session_id':'native-claude'})
  send({'type':'control_request','request_id':'read','request':{'subtype':'can_use_tool','tool_name':'mcp__'+ours+'__read_linked_chat','input':{'chat_id':'x'}}})
  a=read();assert a['response']['request_id']=='read' and a['response']['response']=={'behavior':'allow','updatedInput':{'chat_id':'x'}},a
  send({'type':'control_request','request_id':'history','request':{'subtype':'can_use_tool','tool_name':'mcp__'+ours+'__read_chat_history','input':{'chat_id':'x'}}})
  a=read();assert a['response']['request_id']=='history' and a['response']['response']['behavior']=='allow',a
  send({'type':'control_request','request_id':'start','request':{'subtype':'can_use_tool','tool_name':'mcp__'+ours+'__start_chat','input':{'brief':'b','title':'t'}}})
  a=read();assert a['response']['response']['behavior']=='allow',a
  send({'type':'assistant','message':{'id':'answer','content':[{'type':'text','text':'Started'}]}})
  send({'type':'result','is_error':False})
"##,
    );
    let (events, result) = run_answering(
        ClaudeAdapter::new(&script),
        linked_request(temp.path(), Provider::Claude, PermissionMode::Supervised),
        true,
    )
    .await;
    result.unwrap();
    let cards: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ExecutionEvent::Interaction(interaction) => Some(interaction.title.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1, "{events:?}");
    assert!(cards[0].ends_with("__start_chat"), "{cards:?}");
}
