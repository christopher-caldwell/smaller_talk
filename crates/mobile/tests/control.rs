//! Chat control from a phone, over real TLS against the real services and a scripted provider.
#[path = "support/client.rs"]
mod client;
#[allow(dead_code)]
mod support;

use client::{Client, Reply};
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::Run;
use std::{path::PathBuf, time::Duration};
use support::{Host, host};
use tokio::time::timeout;
use uuid::Uuid;

async fn pair(host: &Host, url: &str) -> (Client, Uuid) {
    let mut client = Client::new(url, &host.certificate);
    let before: Vec<Uuid> = host.mobile.status().devices.iter().map(|d| d.id).collect();
    host.mobile.open_pairing();
    let code = host.mobile.status().code.unwrap();
    let reply = client
        .request("POST", "/api/pair", &[], &json!({"code": code}).to_string())
        .await;
    host.mobile
        .approve(reply.json()["confirmation"].as_str().unwrap())
        .unwrap();
    client.request("POST", "/api/pair/status", &[], "{}").await;
    let device = host
        .mobile
        .status()
        .devices
        .into_iter()
        .find(|d| !before.contains(&d.id))
        .unwrap();
    assert!(!device.control, "pairing never grants control");
    (client, device.id)
}

async fn controlling() -> (Host, Client, Uuid, String) {
    let host = host().await;
    let url = host.mobile.start().await.unwrap();
    let (client, device) = pair(&host, &url).await;
    host.mobile.set_control(device, true).unwrap();
    (host, client, device, url)
}

async fn post(client: &mut Client, path: &str, body: Value) -> Reply {
    client.request("POST", path, &[], &body.to_string()).await
}

async fn act(client: &mut Client, chat: Uuid, body: Value) -> Reply {
    post(client, &format!("/api/control/chats/{chat}/actions"), body).await
}

/// The first snapshot's control state.
async fn state(client: &Client, chat: Uuid) -> Value {
    let mut events = client
        .stream(&format!("/api/stream?chat={chat}"))
        .await
        .unwrap();
    let (name, data) = events.next().await.unwrap();
    assert_eq!(name, "snapshot");
    data["control"].clone()
}

async fn until(client: &Client, chat: Uuid, ready: impl Fn(&Value) -> bool) -> Value {
    timeout(Duration::from_secs(10), async {
        loop {
            let value = state(client, chat).await;
            if ready(&value) {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the state never arrived")
}

async fn next_run(host: &mut Host) -> Run {
    timeout(Duration::from_secs(10), host.runs.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn messages(host: &Host, chat: Uuid) -> Vec<String> {
    host.db
        .list_messages(chat)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect()
}

fn choice() -> Value {
    json!({"provider": "codex", "model": "test-model", "effort": "high", "plan": false})
}

#[tokio::test]
async fn usage_is_read_only_and_belongs_to_control_devices() {
    let mut host = host().await;
    let url = host.mobile.start().await.unwrap();
    let (mut client, device) = pair(&host, &url).await;
    let unsent = Uuid::new_v4();
    let start = json!({
        "chat": unsent,
        "operation": Uuid::new_v4(),
        "choice": { "provider": "codex", "model": "test-model", "plan": false },
        "text": "/usage",
    });

    assert_eq!(
        post(&mut client, "/api/control/chats", start.clone())
            .await
            .status,
        403
    );
    host.mobile.set_control(device, true).unwrap();
    let expected = json!({"provider": "codex", "label": "Codex", "report": "Codex usage fixture"});
    for _ in 0..2 {
        let result = post(&mut client, "/api/control/chats", start.clone()).await;
        assert_eq!(result.json()["usage"], expected);
    }
    assert!(host.db.find_chat(unsent).await.unwrap().is_none());

    let chat = host.chat().await;
    let path = format!("/api/control/chats/{chat}/messages");
    let send = json!({"operation": Uuid::new_v4(), "text": " /usage "});
    assert_eq!(
        post(&mut client, &path, send).await.json()["usage"],
        expected
    );
    let invalid = json!({"operation": Uuid::new_v4(), "text": "/usage extra"});
    assert_eq!(post(&mut client, &path, invalid).await.status, 400);
    assert!(host.db.list_messages(chat).await.unwrap().is_empty());
    assert!(host.runs.try_recv().is_err());
}

#[tokio::test]
async fn draft_usage_routes_to_a_provider_with_no_selectable_models() {
    let mut host = host().await;
    let mut settings = AppSettings {
        default_execution: Some(ExecutionSettings {
            provider: Provider::Gemini,
            ..Default::default()
        }),
        ..Default::default()
    };
    settings.provider_mut(Provider::Gemini).enabled = true;
    for provider in PROVIDERS {
        settings.provider_mut(provider).hidden_models =
            ["test-model".into(), "other-model".into()].into();
    }
    host.db.save_app_settings(&settings).await.unwrap();
    let url = host.mobile.start().await.unwrap();
    let (mut client, device) = pair(&host, &url).await;
    host.mobile.set_control(device, true).unwrap();
    assert_eq!(
        client.get("/api/control/models").await.json()["providers"],
        json!([])
    );

    let draft = Uuid::new_v4();
    for (provider, expected) in [(None, "gemini"), (Some("claude"), "claude")] {
        let mut send = json!({"chat": draft, "operation": Uuid::new_v4(), "text": "/usage"});
        if let Some(provider) = provider {
            send["usage_provider"] = json!(provider);
        }
        let reply = post(&mut client, "/api/control/chats", send).await;
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json()["usage"]["provider"], expected);
    }
    assert!(host.db.find_chat(draft).await.unwrap().is_none());
    assert!(host.runs.try_recv().is_err());
}

#[tokio::test]
async fn read_only_devices_cannot_change_anything_and_control_is_withdrawn_at_once() {
    let host = host().await;
    let url = host.mobile.start().await.unwrap();
    let (mut client, device) = pair(&host, &url).await;
    let chat = host.chat().await;
    let send = json!({"operation": Uuid::new_v4(), "text": "hello"});
    let path = format!("/api/control/chats/{chat}/messages");
    assert_eq!(client.get("/api/session").await.json()["control"], false);
    assert_eq!(post(&mut client, &path, send.clone()).await.status, 403);
    assert_eq!(client.get("/api/control/models").await.status, 403);
    assert_eq!(state(&client, chat).await, Value::Null);

    host.mobile.set_control(device, true).unwrap();
    assert_eq!(client.get("/api/session").await.json()["control"], true);
    assert_eq!(client.get("/api/control/models").await.status, 200);
    // A write from another origin, or with none, is refused before it is read.
    for origin in ["https://elsewhere.test", ""] {
        let reply = client
            .request("POST", &path, &[("Origin", origin)], &send.to_string())
            .await;
        assert_eq!(reply.status, 403, "{origin:?}");
    }
    let mut anonymous = Client::new(&url, &host.certificate);
    assert_eq!(post(&mut anonymous, &path, send.clone()).await.status, 401);
    let mut events = client.stream("/api/stream").await.unwrap();
    let first = events.next().await.unwrap().1;
    assert!(first["manage"]["archived"].is_array());

    host.mobile.set_control(device, false).unwrap();
    assert_eq!(post(&mut client, &path, send.clone()).await.status, 403);
    host.chats
        .rename_chat(chat, "Renamed".into())
        .await
        .unwrap();
    assert!(
        timeout(Duration::from_secs(5), events.next())
            .await
            .unwrap()
            .is_none(),
        "the stream that had control closes"
    );
    assert!(messages(&host, chat).await.is_empty());
    host.mobile.set_control(device, true).unwrap();
    host.mobile.revoke(device).unwrap();
    assert_eq!(post(&mut client, &path, send).await.status, 401);
}

#[tokio::test]
async fn a_first_send_creates_one_chat_and_follow_ups_queue_once() {
    let (mut host, mut client, _, _) = controlling().await;
    let models = client.get("/api/control/models").await.json();
    assert_eq!(models["default"]["model"], "test-model");

    let (chat, operation) = (Uuid::new_v4(), Uuid::new_v4());
    let start = json!({
        "chat": chat, "operation": operation, "project": null, "choice": choice(),
        "text": "Plan the garden beds", "attachments": [],
    });
    // A bad choice saves nothing.
    let mut bad = start.clone();
    bad["choice"]["model"] = "made-up".into();
    bad["operation"] = json!(Uuid::new_v4());
    assert_eq!(
        post(&mut client, "/api/control/chats", bad).await.status,
        409
    );
    assert!(host.chats.find_chat(chat).await.unwrap().is_none());

    let mut second = client.clone();
    let (a, b) = tokio::join!(
        post(&mut client, "/api/control/chats", start.clone()),
        post(&mut second, "/api/control/chats", start.clone()),
    );
    assert_eq!((a.status, b.status), (200, 200), "{} {}", a.body, b.body);
    let run = next_run(&mut host).await;
    assert_eq!(run.request.settings.effort.as_deref(), Some("high"));
    let saved = host.chats.find_chat(chat).await.unwrap().unwrap();
    assert_eq!(saved.title, "Plan the garden beds");
    assert!(matches!(
        host.remote_events.try_recv(),
        Ok(RemoteEvent::ChatCreated(..))
    ));

    let path = format!("/api/control/chats/{chat}/messages");
    let follow = json!({"operation": Uuid::new_v4(), "text": "Add herbs", "attachments": []});
    let desktop_draft = Draft {
        text: "Add herbs".into(),
        ..Default::default()
    };
    host.workspace
        .save_draft(chat, &desktop_draft)
        .await
        .unwrap();
    assert_eq!(post(&mut client, &path, follow.clone()).await.status, 200);
    assert_eq!(host.workspace.draft(chat).await.unwrap(), desktop_draft);
    assert_eq!(post(&mut client, &path, follow.clone()).await.status, 200);
    let mut changed = follow.clone();
    changed["text"] = "Something else".into();
    assert_eq!(post(&mut client, &path, changed).await.status, 409);
    for text in ["   ", "/compact extra", "/extension list"] {
        let body = json!({"operation": Uuid::new_v4(), "text": text});
        assert_eq!(post(&mut client, &path, body).await.status, 400, "{text:?}");
    }
    let queued = until(&client, chat, |s| s["queue"].as_array().unwrap().len() == 1).await;
    let entry = queued["queue"][0]["id"].clone();

    // Editing takes it off the Mac; a retry of the original send must not bring it back.
    let taken = act(&mut client, chat, json!({"action": "edit", "entry": entry})).await;
    assert_eq!(taken.json()["text"], "Add herbs");
    assert_eq!(
        act(
            &mut client,
            chat,
            json!({"action": "remove", "entry": entry})
        )
        .await
        .status,
        409
    );
    assert_eq!(post(&mut client, &path, follow).await.status, 200);
    assert!(
        state(&client, chat).await["queue"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Changes that would race the running response are refused.
    for body in [
        json!({"action": "model", "choice": choice()}),
        json!({"action": "assign", "project": null}),
        json!({"action": "archive", "archived": true}),
    ] {
        assert_eq!(
            act(&mut client, chat, body.clone()).await.status,
            409,
            "{body}"
        );
    }
    run.answer("Done");
    host.finished(chat).await;
    assert_eq!(
        messages(&host, chat).await,
        ["Plan the garden beds", "Done"]
    );
    let mut access = choice();
    access["permission"] = "full_access".into();
    assert_eq!(
        act(
            &mut client,
            chat,
            json!({"action": "model", "choice": access})
        )
        .await
        .status,
        400
    );
    access["permission"] = "supervised".into();
    assert_eq!(
        act(
            &mut client,
            chat,
            json!({"action": "model", "choice": access})
        )
        .await
        .status,
        200
    );
    assert_eq!(state(&client, chat).await["permission"], "Supervised");
}

#[tokio::test]
async fn an_unsupported_plan_request_cannot_silently_select_chat_mode() {
    let (host, mut client, _, _) = controlling().await;
    let mut settings = host.settings.load().await.unwrap();
    settings.provider_mut(Provider::OpenCode).enabled = true;
    host.settings.save(&settings).await.unwrap();
    let chat = host.chat().await;
    let mut body = json!({"action": "model", "choice": choice()});
    body["choice"]["provider"] = "opencode".into();
    body["choice"]["plan"] = true.into();
    assert_eq!(act(&mut client, chat, body.clone()).await.status, 400);
    body["choice"]["plan"] = false.into();
    assert_eq!(act(&mut client, chat, body).await.status, 200);
}

#[tokio::test]
async fn compact_from_phone_uses_the_chat_coordinator_once() {
    let (mut host, mut client, _, _) = controlling().await;
    let chat = host.chat().await;
    let path = format!("/api/control/chats/{chat}/messages");
    let compact = json!({"operation": Uuid::new_v4(), "text": "/compact"});
    let reply = post(&mut client, &path, compact.clone()).await;
    assert_eq!(reply.status, 400);
    assert!(
        reply
            .body
            .contains("establish the current provider session")
    );

    let run = host.send(chat, "First turn").await;
    run.events
        .send(ExecutionEvent::BindingEstablished(ExecutionBinding {
            adapter_key: run.request.settings.provider.key().into(),
            native_session_id: "test-session".into(),
            instructions_fingerprint: None,
        }))
        .unwrap();
    run.answer("First reply");
    host.finished(chat).await;

    let run = host.send(chat, "Second turn").await;
    assert_eq!(post(&mut client, &path, compact.clone()).await.status, 409);
    run.answer("Second reply");
    host.finished(chat).await;

    assert_eq!(post(&mut client, &path, compact.clone()).await.status, 200);
    assert_eq!(post(&mut client, &path, compact).await.status, 200);
    let result = timeout(Duration::from_secs(5), async {
        loop {
            if let QueueEvent::CompactionFinished(id, result) = host.events.recv().await.unwrap()
                && id == chat
            {
                return result;
            }
        }
    })
    .await
    .unwrap();
    // The scripted provider has no compaction adapter. Its error proves the command reached it.
    assert!(matches!(result, Err(CompactConversationError::Provider(_))));
    assert_eq!(
        messages(&host, chat).await,
        ["First turn", "First reply", "Second turn", "Second reply"]
    );
}

#[tokio::test]
async fn stop_and_steer_name_the_attempt_the_phone_saw() {
    let (mut host, mut client, _, _) = controlling().await;
    let chat = host.chat().await;
    let run = host.send(chat, "first").await;
    let attempt = until(&client, chat, |s| s["attempt"].is_string()).await["attempt"].clone();

    run.events
        .send(ExecutionEvent::SteeringAvailable(true))
        .unwrap();
    host.enqueue(chat, "also this").await;
    let ready = until(&client, chat, |s| {
        s["steer"] == true && s["queue"].as_array().unwrap().len() == 1
    })
    .await;
    let entry = ready["queue"][0]["id"].clone();
    let stale = json!({"action": "steer", "attempt": Uuid::new_v4(), "entry": entry});
    assert_eq!(act(&mut client, chat, stale).await.status, 409);
    let steer = json!({"action": "steer", "attempt": attempt, "entry": entry});
    assert_eq!(act(&mut client, chat, steer).await.status, 200);
    let mut run = run;
    let command = run.controls.recv().await.unwrap();
    run.events
        .send(ExecutionEvent::InputAccepted(command.input.clone()))
        .unwrap();
    command.result.send(SteerOutcome::Accepted).unwrap();

    let old = json!({"action": "stop", "attempt": Uuid::new_v4()});
    assert_eq!(act(&mut client, chat, old).await.status, 409);
    let stop = json!({"action": "stop", "attempt": attempt});
    assert_eq!(act(&mut client, chat, stop.clone()).await.status, 200);
    host.finished(chat).await;
    let next = host.send(chat, "second").await;
    until(&client, chat, |s| s["attempt"].is_string()).await;
    assert_eq!(
        act(&mut client, chat, stop).await.status,
        409,
        "a late stop"
    );
    next.answer("ok");
    host.finished(chat).await;
}

fn question(id: &str, secret: bool, deferred: bool) -> Interaction {
    Interaction {
        id: id.into(),
        title: "A question".into(),
        kind: InteractionKind::Questions(vec![Question {
            id: "q".into(),
            prompt: "Which color?".into(),
            options: vec!["Green".into(), "Blue".into()],
            multiple: false,
            secret,
        }]),
        deferred,
    }
}

async fn card(client: &Client, chat: Uuid) -> Value {
    until(client, chat, |s| !s["cards"].as_array().unwrap().is_empty()).await["cards"][0].clone()
}

#[tokio::test]
async fn requests_are_answered_once_and_unsafe_ones_stay_on_the_mac() {
    let (mut host, mut client, _, _) = controlling().await;
    let chat = host.chat().await;
    let mut run = host.send(chat, "ask").await;
    run.events
        .send(ExecutionEvent::Interaction(question("r1", false, false)))
        .unwrap();
    let shown = card(&client, chat).await;
    let token = shown["token"].clone();
    let respond = |token: &Value, answers: Value| json!({"action": "respond", "token": token, "approved": true, "answers": answers});
    for answers in [
        json!({}),
        json!({"q": ["Green", "Blue"]}),
        json!({"x": ["y"]}),
    ] {
        let reply = act(&mut client, chat, respond(&token, answers)).await;
        assert_eq!(reply.status, 400, "{}", reply.body);
    }
    let good = respond(&token, json!({"q": ["Green"]}));
    let mut second = client.clone();
    let (a, b) = tokio::join!(
        act(&mut client, chat, good.clone()),
        act(&mut second, chat, good.clone())
    );
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
    let response = run.responses.recv().await.unwrap();
    assert_eq!(response.answers["q"], ["Green"]);
    assert!(run.responses.try_recv().is_err(), "forwarded once");

    // The provider reuses its id: the old card's identity no longer answers it.
    run.events
        .send(ExecutionEvent::Interaction(question("r1", false, false)))
        .unwrap();
    let again = card(&client, chat).await;
    assert_ne!(again["token"], token);
    assert_eq!(act(&mut client, chat, good).await.status, 409);
    run.events
        .send(ExecutionEvent::InteractionResolved("r1".into()))
        .unwrap();

    run.events
        .send(ExecutionEvent::Interaction(question("r2", true, false)))
        .unwrap();
    let secret = until(&client, chat, |s| s["cards"][0]["macOnly"] == true).await;
    let secret = &secret["cards"][0];
    assert!(!secret.to_string().contains("Which color"));
    let reply = act(
        &mut client,
        chat,
        respond(&secret["token"], json!({"q": ["x"]})),
    )
    .await;
    assert_eq!(reply.status, 400);
    assert!(run.responses.try_recv().is_err());
    run.answer("done");
    host.finished(chat).await;
}

#[tokio::test]
async fn declining_a_mac_only_link_unblocks_the_phone_chat() {
    let (mut host, mut client, _, _) = controlling().await;
    let chat = host.chat().await;
    let mut run = host.send(chat, "Ask for a link").await;
    run.events
        .send(ExecutionEvent::Interaction(Interaction {
            id: "browser-step".into(),
            title: "Open a link".into(),
            kind: InteractionKind::OpenLink(
                LinkRequest::new(
                    "test".into(),
                    "Open a browser step.".into(),
                    "https://example.invalid/private-step",
                    None,
                )
                .unwrap(),
            ),
            deferred: false,
        }))
        .unwrap();
    let shown = card(&client, chat).await;
    assert_eq!(shown["macOnly"], true);
    assert_eq!(shown["kind"], "link");
    assert!(!shown.to_string().contains("private-step"));
    let mut answer = json!({"action":"respond", "token":shown["token"], "approved":true});
    assert_eq!(act(&mut client, chat, answer.clone()).await.status, 400);
    assert!(run.responses.try_recv().is_err());

    host.enqueue(chat, "Use a different approach").await;
    answer["approved"] = false.into();
    assert_eq!(act(&mut client, chat, answer.clone()).await.status, 200);
    let response = timeout(Duration::from_secs(5), run.responses.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.elicitation, Some(ElicitationReply::Decline));
    assert_eq!(act(&mut client, chat, answer).await.status, 409);
    run.answer("Continuing without the link.");
    let next = next_run(&mut host).await;
    assert_eq!(next.request.prompt, "Use a different approach");
    next.answer("Handled the follow-up.");
}

#[tokio::test]
async fn leaving_plan_and_deferred_questions_follow_the_desktop_rules() {
    let (mut host, mut client, _, _) = controlling().await;
    let chat = host.chat().await;
    let mut plan = choice();
    plan["plan"] = true.into();
    let body = json!({"action": "model", "choice": plan});
    assert_eq!(act(&mut client, chat, body).await.status, 200);
    let mut run = host.send(chat, "plan it").await;
    assert!(run.request.settings.plan_mode);
    run.events
        .send(ExecutionEvent::Interaction(Interaction {
            id: "leave".into(),
            title: "Ready to build?".into(),
            kind: InteractionKind::LeavePlan {
                detail: "1. Dig".into(),
            },
            deferred: false,
        }))
        .unwrap();
    let shown = card(&client, chat).await;
    assert_eq!(shown["kind"], "plan");
    let approve = json!({"action": "respond", "token": shown["token"], "approved": true});
    assert_eq!(act(&mut client, chat, approve.clone()).await.status, 200);
    assert!(run.responses.recv().await.unwrap().approved);
    assert!(
        !host
            .workspace
            .preferences(chat)
            .await
            .unwrap()
            .execution
            .plan_mode
    );
    assert_eq!(act(&mut client, chat, approve).await.status, 409);

    run.events
        .send(ExecutionEvent::Interaction(question("later", false, true)))
        .unwrap();
    let shown = until(&client, chat, |s| s["cards"][0]["deferred"] == true).await;
    let answer = json!({
        "action": "respond", "token": shown["cards"][0]["token"], "approved": true,
        "answers": {"q": ["Blue"]},
    });
    assert_eq!(act(&mut client, chat, answer.clone()).await.status, 200);
    assert_eq!(act(&mut client, chat, answer).await.status, 409);
    let waiting = state(&client, chat).await;
    assert_eq!(
        waiting["queue"][0]["text"], "Blue",
        "sent as the next message"
    );
    run.answer("built");
    host.finished(chat).await;
    next_run(&mut host).await.answer("ok");
}

#[tokio::test]
async fn deferred_replies_from_the_card_and_composer_reach_the_live_turn() {
    let (mut host, mut client, _, _) = controlling().await;
    let chat = host.chat().await;
    let mut run = host.send(chat, "ask a question").await;
    run.events
        .send(ExecutionEvent::SteeringAvailable(true))
        .unwrap();
    for (question_id, text) in [("first", "Blue"), ("second", "Any dark color")] {
        run.events
            .send(ExecutionEvent::Interaction(question(
                question_id,
                false,
                true,
            )))
            .unwrap();
        let shown = until(&client, chat, |s| s["cards"][0]["deferred"] == true).await;
        let reply = if question_id == "first" {
            act(
                &mut client,
                chat,
                json!({
                    "action": "respond", "token": shown["cards"][0]["token"],
                    "approved": true, "answers": {"q": [text]},
                }),
            )
            .await
        } else {
            post(
                &mut client,
                &format!("/api/control/chats/{chat}/messages"),
                json!({"operation": Uuid::new_v4(), "text": text}),
            )
            .await
        };
        assert_eq!(reply.status, 200);
        let command = timeout(Duration::from_secs(5), run.controls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(command.input.prompt, text);
        run.events
            .send(ExecutionEvent::InputAccepted(command.input))
            .unwrap();
        command.result.send(SteerOutcome::Accepted).unwrap();
        until(&client, chat, |s| {
            s["cards"].as_array().is_some_and(Vec::is_empty)
        })
        .await;
    }
    run.answer("ok");
    host.finished(chat).await;
    let history = messages(&host, chat).await;
    assert_eq!(history.iter().filter(|text| *text == "Blue").count(), 1);
    assert_eq!(
        history
            .iter()
            .filter(|text| *text == "Any dark color")
            .count(),
        1
    );
}

#[tokio::test]
async fn projects_chats_files_and_search_are_saved_on_the_host() {
    let (mut host, mut client, _, url) = controlling().await;
    let folder = host.temp.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let source = host
        .workspace
        .save_project(Project {
            id: Uuid::new_v4(),
            name: "Source".into(),
            folder: Some(folder),
        })
        .await
        .unwrap();

    let project = Uuid::new_v4();
    let create =
        json!({"action": "create", "id": project, "name": "Garden", "folder_from": source.id});
    for _ in 0..2 {
        assert_eq!(
            post(&mut client, "/api/control/projects", create.clone())
                .await
                .status,
            200
        );
    }
    let saved = host.workspace.list_projects().await.unwrap();
    assert_eq!(saved.len(), 2);
    let garden = saved.iter().find(|p| p.id == project).unwrap();
    assert_eq!(garden.folder, source.folder);
    let path = json!({"action": "create", "id": Uuid::new_v4(), "name": "x", "folder": "/etc"});
    post(&mut client, "/api/control/projects", path).await;
    assert!(
        host.workspace
            .list_projects()
            .await
            .unwrap()
            .iter()
            .all(|p| p.folder != Some(PathBuf::from("/etc")))
    );

    let upload = client
        .request(
            "POST",
            "/api/control/attachments?name=..%2F..%2Fnotes.txt",
            &[],
            "soil is acidic",
        )
        .await;
    assert_eq!(upload.status, 200, "{}", upload.body);
    assert_eq!(upload.json()["name"], "notes.txt");
    let file = upload.json()["id"].as_str().unwrap().to_owned();

    // Another paired phone cannot send the first one's upload.
    let (mut other, other_device) = pair(&host, &url).await;
    host.mobile.set_control(other_device, true).unwrap();
    let image = client
        .request_bytes(
            "POST",
            "/api/control/attachments?name=blue-square.png",
            &[],
            include_bytes!("../../desktop/tests/fixtures/blue-square.png"),
        )
        .await;
    assert_eq!(image.status, 200, "{}", image.body);
    let image = image.json();
    let preview = format!(
        "/api/control/attachments/{}/preview",
        image["id"].as_str().unwrap()
    );
    let thumbnail = client.get(&preview).await;
    assert_eq!(thumbnail.status, 200);
    assert_eq!(thumbnail.header("content-type"), Some("image/png"));
    assert_eq!(other.get(&preview).await.status, 404);
    assert_eq!(
        client
            .get(&format!("/api/control/attachments/{file}/preview"))
            .await
            .status,
        404
    );
    let chat = host.chat().await;
    let messages_path = format!("/api/control/chats/{chat}/messages");
    let body =
        json!({"operation": Uuid::new_v4(), "text": "**rhubarb** notes", "attachments": [file]});
    assert_eq!(
        post(&mut other, &messages_path, body.clone()).await.status,
        409
    );
    assert_eq!(post(&mut client, &messages_path, body).await.status, 200);
    let run = next_run(&mut host).await;
    assert_eq!(run.request.attachments[0].name, "notes.txt");
    run.answer("noted");
    host.finished(chat).await;
    let files = client
        .get(&format!("/api/control/chats/{chat}/attachments"))
        .await
        .json();
    assert_eq!(files["files"][0]["name"], "notes.txt");
    let download = client
        .get(&format!("/api/control/chats/{chat}/attachments/{file}"))
        .await;
    assert_eq!(download.body, "soil is acidic");
    assert!(
        download
            .header("content-disposition")
            .unwrap()
            .starts_with("attachment")
    );
    let elsewhere = host.chat().await;
    assert_eq!(
        client
            .get(&format!(
                "/api/control/chats/{elsewhere}/attachments/{file}"
            ))
            .await
            .status,
        404
    );

    let hits = client.get("/api/control/search?q=rhubarb").await.json();
    assert_eq!(hits["hits"][0]["chat"], json!(chat));
    assert!(hits["hits"][0]["message"].is_string());

    let assign = json!({"action": "assign", "project": project});
    assert_eq!(act(&mut client, chat, assign).await.status, 200);
    let hidden = format!("/api/control/search?q=rhubarb&hidden={project}");
    assert_eq!(client.get(&hidden).await.json()["hits"], json!([]));
    assert_eq!(
        client.get("/api/control/search?q=rhubarb").await.json()["hits"][0]["chat"],
        json!(chat)
    );

    for body in [
        json!({"action": "rename", "title": "Soil"}),
        json!({"action": "archive", "archived": true}),
    ] {
        assert_eq!(act(&mut client, chat, body).await.status, 200);
    }
    let late = json!({"operation": Uuid::new_v4(), "text": "no"});
    assert_eq!(post(&mut client, &messages_path, late).await.status, 409);
    let past = client
        .get(&format!("/api/control/archived/{chat}"))
        .await
        .json();
    assert_eq!(past["title"], "Soil");
    assert_eq!(past["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        past["messages"][0]["html"],
        "<p><strong>rhubarb</strong> notes</p>\n"
    );
    let listed = client.get("/api/control/projects").await.json();
    assert_eq!(listed["archived"][0]["project"], json!(project));
    let restore = json!({"action": "archive", "archived": false});
    assert_eq!(act(&mut client, chat, restore).await.status, 200);

    let remove = json!({"action": "remove", "id": project});
    assert_eq!(
        post(&mut client, "/api/control/projects", remove)
            .await
            .status,
        200
    );
    assert_eq!(
        host.workspace.preferences(chat).await.unwrap().project_id,
        None
    );
    assert_eq!(
        act(&mut client, chat, json!({"action": "delete"}))
            .await
            .status,
        200
    );
    assert!(host.chats.find_chat(chat).await.unwrap().is_none());
    assert_eq!(
        act(&mut client, chat, json!({"action": "delete"}))
            .await
            .status,
        404
    );
}
