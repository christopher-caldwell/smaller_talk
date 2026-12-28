//! Gates for phases 1–3, through real TLS connections to the real service.
#[path = "support/client.rs"]
mod client;
mod support;

use client::{Client, Events};
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_mobile::{Mobile, StartError};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use support::{Host, host};
use tokio::{io::AsyncReadExt, net::TcpStream, time::timeout};
use uuid::Uuid;

async fn started() -> (Host, String) {
    let host = host().await;
    let url = host.mobile.start().await.unwrap();
    (host, url)
}

/// The whole flow: a code from the Mac, then the Mac's approval.
async fn paired(host: &Host, url: &str) -> Client {
    let mut client = Client::new(url, &host.certificate);
    host.mobile.open_pairing();
    let code = host.mobile.status().code.unwrap();
    let reply = client
        .request("POST", "/api/pair", &[], &json!({"code": code}).to_string())
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let shown = reply.json()["confirmation"].as_str().unwrap().to_owned();
    let waiting = client.request("POST", "/api/pair/status", &[], "{}").await;
    assert_eq!(waiting.json()["state"], "waiting");
    assert_eq!(client.get("/api/session").await.status, 401);
    assert_eq!(host.mobile.status().pending, Some(shown.clone()));
    host.mobile.approve(&shown).unwrap();
    let approved = client.request("POST", "/api/pair/status", &[], "{}").await;
    assert_eq!(approved.json()["state"], "approved");
    let cookie = approved.header("set-cookie").unwrap();
    for attribute in ["__Host-", "Secure", "HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(cookie.contains(attribute), "{cookie}");
    }
    assert_eq!(client.get("/api/session").await.status, 200);
    client
}

#[tokio::test]
async fn overview_orders_by_last_message_and_exposes_linked_parents() {
    let (host, url) = started().await;
    let parent = host.chat().await;
    let child = Uuid::new_v4();
    let created_at = chrono::Utc::now();
    host.db
        .start_linked_chat(
            NewChat {
                id: child,
                title: "Linked child".into(),
                created_at,
                binding: None,
            },
            ChatPreferences::default(),
            QueuedMessage {
                id: Uuid::new_v4(),
                chat_id: child,
                draft: Draft {
                    text: "Linked brief".into(),
                    ..Default::default()
                },
                state: "pending".into(),
                error: None,
            },
            parent,
        )
        .await
        .unwrap();
    let updated_at = created_at + chrono::Duration::seconds(1);
    host.db
        .append_message(NewMessage {
            id: Uuid::new_v4(),
            chat_id: parent,
            role: MessageRole::User,
            body:
                "**Follow up**\nNext line\n| Test | Status |\n| --- | --- |\n| `example` | Pass |"
                    .into(),
            created_at: updated_at,
        })
        .await
        .unwrap();

    let client = paired(&host, &url).await;
    let mut list = client.stream("/api/stream").await.unwrap();
    let (_, overview) = list.next().await.unwrap();
    let chats = &overview["list"]["chats"];
    assert_eq!(chats[0]["id"], json!(parent));
    assert_eq!(chats[0]["updatedAt"], updated_at.timestamp_millis());
    assert_eq!(chats[1]["id"], json!(child));
    assert_eq!(chats[1]["parent"], json!(parent));
    assert_eq!(chats[1]["updatedAt"], created_at.timestamp_millis());

    let mut conversation = client
        .stream(&format!("/api/stream?chat={parent}"))
        .await
        .unwrap();
    let (_, detail) = conversation.next().await.unwrap();
    assert_eq!(detail["state"]["updatedAt"], chats[0]["updatedAt"]);
    let message = &detail["history"]["messages"][0];
    assert_eq!(message["role"], "user");
    let html = message["html"].as_str().unwrap();
    assert!(html.contains("<strong>Follow up</strong><br />"));
    assert!(html.contains("<table>"));
    assert!(html.contains("<code>example</code>"));
}

#[tokio::test]
async fn remembered_stream_renews_the_cookie_and_the_saved_device_after_restart() {
    let (host, url) = started().await;
    let mut client = Client::new(&url, &host.certificate);
    host.mobile.open_pairing();
    let code = host.mobile.status().code.unwrap();
    let reply = client
        .request("POST", "/api/pair", &[], &json!({"code":code}).to_string())
        .await;
    host.mobile
        .approve_remembered(reply.json()["confirmation"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        client
            .request("POST", "/api/pair/status", &[], "{}")
            .await
            .status,
        200
    );
    host.mobile.stop().await;
    let dir = host.temp.path().join("mobile");
    let path = dir.join("devices.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved[0]["remembered"], true);
    let before = saved[0]["expires"].as_u64().unwrap() - 172800;
    saved[0]["expires"] = json!(before);
    std::fs::write(&path, saved.to_string()).unwrap();
    let restarted = Mobile::new(dir, host.monitor.clone());
    let mut resumed = Client::new(&restarted.start().await.unwrap(), &host.certificate);
    resumed.cookies = client.cookies;
    let cookie = resumed.stream_cookie().await.unwrap();
    assert!(cookie.contains("Max-Age=2592000; Secure; HttpOnly; SameSite=Strict"));
    assert!(restarted.status().devices[0].expires > before);
    assert!(resumed.stream_cookie().await.is_none());
    restarted.revoke(restarted.status().devices[0].id).unwrap();
    assert_eq!(resumed.get("/api/session").await.status, 401);
}

/// Applies events the way the page does.
#[derive(Default, Debug)]
struct Screen {
    state: Value,
    messages: BTreeMap<String, String>,
    live: Option<(String, u64, String)>,
}

impl Screen {
    fn apply(&mut self, data: &Value) {
        if let Some(state) = data.get("state") {
            self.state = state.clone();
        }
        if let Some(history) = data.get("history") {
            if history["reset"] == true {
                self.messages.clear();
            }
            for message in history["messages"].as_array().unwrap() {
                let body = message.get("text").or_else(|| message.get("html")).unwrap();
                self.messages.insert(
                    message["id"].as_str().unwrap().into(),
                    body.as_str().unwrap().into(),
                );
            }
        }
        match data.get("live") {
            Some(Value::Null) => self.live = None,
            Some(live) => {
                let id = live["id"].as_str().unwrap().to_owned();
                let generation = live["generation"].as_u64().unwrap();
                let text = live["text"].as_str().unwrap();
                if live["from"] == 0 {
                    self.live = Some((id, generation, text.into()));
                } else {
                    let held = self.live.as_mut().expect("a suffix needs a base");
                    assert_eq!((&held.0, held.1), (&id, generation));
                    assert_eq!(live["from"], held.2.len(), "a suffix applies once");
                    held.2.push_str(text);
                }
            }
            None => {}
        }
    }

    /// Read until the screen satisfies `done`.
    async fn until(&mut self, events: &mut Events, done: impl Fn(&Screen) -> bool) {
        timeout(Duration::from_secs(5), async {
            while !done(self) {
                let (name, data) = events.next().await.expect("stream closed");
                assert_ne!(name, "gone");
                self.apply(&data);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never converged: {self:?}"));
    }

    fn contains(&self, text: &str) -> bool {
        self.messages.values().any(|body| body.contains(text))
    }

    fn live_text(&self) -> &str {
        self.live.as_ref().map_or("", |l| &l.2)
    }
}

async fn closed(events: &mut Events) {
    timeout(Duration::from_secs(3), async {
        while events.next().await.is_some() {}
    })
    .await
    .expect("the stream stayed open");
}

#[tokio::test]
async fn an_unpaired_browser_learns_nothing() {
    let (host, url) = started().await;
    let chat = host.chat().await;
    host.chats
        .rename_chat(chat, "Secret title".into())
        .await
        .unwrap();
    let mut client = Client::new(&url, &host.certificate);
    for path in [
        "/",
        &format!("/chats/{chat}"),
        "/app.js",
        "/app.css",
        "/api/health",
    ] {
        let reply = client.get(path).await;
        assert_eq!(reply.status, 200);
        assert!(!reply.body.contains("Secret title"));
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        assert!(
            reply
                .header("content-security-policy")
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert_eq!(reply.header("access-control-allow-origin"), None);
    }
    let id = Uuid::new_v4();
    for path in [
        "/api/session".to_owned(),
        format!("/api/chats/{chat}/history?at=1&id={id}"),
        format!("/api/chats/{chat}/messages/{id}?offset=0"),
    ] {
        assert_eq!(client.get(&path).await.status, 401, "{path}");
    }
    assert_eq!(client.stream("/api/stream").await.err(), Some(401));
    client
        .cookies
        .push(("__Host-st_session".into(), "forged".into()));
    assert_eq!(client.get("/api/session").await.status, 401);
    client.cookies.clear();

    let wrong_host = client
        .request("GET", "/api/health", &[("Host", "evil.example")], "")
        .await;
    assert_eq!(wrong_host.status, 421);
    host.mobile.open_pairing();
    let code = json!({"code": host.mobile.status().code.unwrap()}).to_string();
    for headers in [
        [("Origin", "https://evil.example")],
        [("Origin", "null")],
        // Sends none at all.
        [("Origin", "")],
        [("Sec-Fetch-Site", "cross-site")],
    ] {
        let reply = client.request("POST", "/api/pair", &headers, &code).await;
        assert_eq!(reply.status, 403, "{headers:?}");
    }
    let oversized = format!("{{\"code\":\"{}\"}}", "1".repeat(4096));
    assert_eq!(
        client
            .request("POST", "/api/pair", &[], &oversized)
            .await
            .status,
        413
    );
    // None of those spent the code.
    assert!(host.mobile.status().code.is_some());
}

#[tokio::test]
async fn two_readers_converge_after_one_stalls() {
    let (mut host, url) = started().await;
    let chat = host.chat().await;
    let run = host.send(chat, "first question").await;
    run.events
        .send(ExecutionEvent::TextDelta("Partial ünï ".into()))
        .unwrap();
    // Both join a turn already running in a chat no window has opened.
    let client = paired(&host, &url).await;
    let other = paired(&host, &url).await;
    let path = format!("/api/stream?chat={chat}");
    let mut fast = client.stream(&path).await.unwrap();
    let mut slow = other.stream(&path).await.unwrap();
    let (mut a, mut b) = (Screen::default(), Screen::default());
    a.until(&mut fast, |s| s.live_text() == "Partial ünï ")
        .await;
    assert!(a.contains("first question"));

    run.events
        .send(ExecutionEvent::TextDelta("text".into()))
        .unwrap();
    a.until(&mut fast, |s| s.live_text() == "Partial ünï text")
        .await;
    run.events
        .send(ExecutionEvent::TextSnapshot("Replaced".into()))
        .unwrap();
    a.until(&mut fast, |s| s.live_text() == "Replaced").await;
    run.events
        .send(ExecutionEvent::Interaction(Interaction {
            id: "ask-1".into(),
            title: "A question".into(),
            kind: InteractionKind::Questions(vec![Question {
                id: "q".into(),
                prompt: "Which color?".into(),
                options: vec!["Blue".into()],
                multiple: false,
                secret: false,
            }]),
            deferred: false,
        }))
        .unwrap();
    a.until(&mut fast, |s| s.state["status"] == "waiting").await;
    assert_eq!(
        a.state["pending"][0]["questions"][0]["prompt"],
        "Which color?"
    );

    // Answering on the Mac clears the card on the phone.
    host.queue.respond(RespondQueueInput {
        chat_id: chat,
        response: InteractionResponse {
            id: "ask-1".into(),
            approved: true,
            ..Default::default()
        },
    });
    a.until(&mut fast, |s| s.state["pending"] == json!([]))
        .await;
    run.answer(" and saved.");
    host.finished(chat).await;
    a.until(&mut fast, |s| {
        s.live.is_none() && s.contains("Replaced and saved.") && s.state["status"] == "idle"
    })
    .await;

    let run = host.send(chat, "second question").await;
    run.answer("Second answer");
    host.finished(chat).await;
    // The saved answer may appear before the completed queue row is removed.
    let done = |s: &Screen| {
        s.live.is_none()
            && s.contains("Second answer")
            && s.state["status"] == "idle"
            && s.state["queued"] == 0
    };
    a.until(&mut fast, done).await;
    // The reader that read nothing all along ends in the same place.
    b.until(&mut slow, done).await;
    assert_eq!(a.messages, b.messages);
    assert_eq!(a.messages.len(), 4, "no duplicates: {:?}", a.messages);
    assert_eq!(a.state, b.state);
}

#[tokio::test]
async fn text_is_batched_and_status_is_not() {
    let (mut host, url) = started().await;
    let chat = host.chat().await;
    let run = host.send(chat, "go").await;
    let client = paired(&host, &url).await;
    let mut events = client
        .stream(&format!("/api/stream?chat={chat}"))
        .await
        .unwrap();
    let mut screen = Screen::default();
    screen.apply(&events.next().await.unwrap().1);
    run.events
        .send(ExecutionEvent::TextDelta("0".into()))
        .unwrap();
    screen.until(&mut events, |s| s.live_text() == "0").await;

    let writer = run.events.clone();
    tokio::spawn(async move {
        for _ in 0..100 {
            writer.send(ExecutionEvent::TextDelta("x".into())).unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let started = tokio::time::Instant::now();
    let (mut count, mut longest, mut last) = (0, Duration::ZERO, started);
    while screen.live_text().len() < 101 {
        screen.apply(&events.next().await.unwrap().1);
        count += 1;
        longest = longest.max(last.elapsed());
        last = tokio::time::Instant::now();
    }
    println!(
        "100 deltas in {:?} arrived as {count} events; longest gap {longest:?}",
        started.elapsed()
    );
    assert!((5..=25).contains(&count), "{count} events");
    assert!(longest < Duration::from_millis(400), "{longest:?}");

    let sent = tokio::time::Instant::now();
    run.events
        .send(ExecutionEvent::Activity(Activity::Thinking))
        .unwrap();
    screen
        .until(&mut events, |s| s.state["status"] == "thinking")
        .await;
    println!("status arrived in {:?}", sent.elapsed());
    run.answer("");
    host.finished(chat).await;
}

#[tokio::test]
async fn cards_that_outlive_the_turn_and_dismissed_questions_clear() {
    let (mut host, url) = started().await;
    let chat = host.chat().await;
    let run = host.send(chat, "go").await;
    let client = paired(&host, &url).await;
    let mut events = client
        .stream(&format!("/api/stream?chat={chat}"))
        .await
        .unwrap();
    let mut list = client.stream("/api/stream").await.unwrap();
    host.approvals
        .offer(
            chat,
            "Start a chat?",
            ApprovalPresentation {
                action: ApprovalAction::Tool,
                fields: Vec::new(),
                explanation: None,
                raw_arguments: "/private/path".into(),
                allow_label: "Allow".into(),
                linked_chat: None,
            },
            async {},
        )
        .unwrap();
    run.events
        .send(ExecutionEvent::Interaction(Interaction {
            id: "later".into(),
            title: "Another question".into(),
            kind: InteractionKind::Questions(vec![Question {
                id: "s".into(),
                prompt: "Paste the password".into(),
                options: vec![],
                multiple: false,
                secret: true,
            }]),
            deferred: true,
        }))
        .unwrap();
    let mut screen = Screen::default();
    screen
        .until(&mut events, |s| {
            s.state["pending"].as_array().is_some_and(|p| p.len() == 2)
        })
        .await;
    let shown = screen.state.to_string();
    assert!(
        !shown.contains("password") && !shown.contains("/private/path"),
        "{shown}"
    );

    let offer = loop {
        match host.events.recv().await.unwrap() {
            QueueEvent::Conversation(ConversationEvent::Interaction { interaction, .. })
                if AppApprovals::owns(&interaction.id) =>
            {
                break interaction.id;
            }
            _ => {}
        }
    };
    run.answer("done");
    host.finished(chat).await;
    screen
        .until(&mut events, |s| s.state["status"] == "idle")
        .await;
    assert_eq!(screen.state["pending"].as_array().unwrap().len(), 2);

    host.approvals.answer(
        chat,
        &InteractionResponse {
            id: offer,
            approved: false,
            ..Default::default()
        },
    );
    host.live.dismiss_deferred(chat);
    screen
        .until(&mut events, |s| s.state["pending"] == json!([]))
        .await;
    timeout(Duration::from_secs(3), async {
        loop {
            let (_, data) = list.next().await.unwrap();
            if data["list"]["chats"][0]["attention"] == false {
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reads_change_nothing_and_archived_or_deleted_chats_disappear() {
    let (mut host, url) = started().await;
    let chat = host.chat().await;
    let run = host.send(chat, "will fail").await;
    host.enqueue(chat, "waiting behind it").await;
    // The turn ends only once the provider also stops sending.
    drop(run.events);
    run.finish
        .send(Err("/secret/provider/error".into()))
        .unwrap();
    host.finished(chat).await;
    let mut client = paired(&host, &url).await;
    let path = format!("/api/stream?chat={chat}");
    let mut events = client.stream(&path).await.unwrap();
    let mut screen = Screen::default();
    screen
        .until(&mut events, |s| s.state["status"] == "paused")
        .await;
    assert_eq!(screen.state["queued"], 2);
    assert!(
        !screen.state.to_string().contains("secret"),
        "{}",
        screen.state
    );
    drop(events);
    let queue = host.db.queue(chat).await.unwrap();
    assert!(queue.paused.is_some() && queue.entries.len() == 2);
    assert!(host.runs.try_recv().is_err(), "nothing was resumed");

    let other = host.chat().await;
    let mut deleted = client
        .stream(&format!("/api/stream?chat={other}"))
        .await
        .unwrap();
    assert_eq!(deleted.next().await.unwrap().0, "snapshot");
    host.chats.delete_chat(other).await.unwrap();
    assert_eq!(deleted.next().await.unwrap().0, "gone");

    host.queue.remove(RemoveQueueInput {
        chat_id: chat,
        entry_id: queue.entries[0].id,
    });
    host.queue.remove(RemoveQueueInput {
        chat_id: chat,
        entry_id: queue.entries[1].id,
    });
    while !host.db.queue(chat).await.unwrap().entries.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    host.queue.set_archived(chat, true).await.unwrap();
    assert_eq!(
        client.stream(&path).await.unwrap().next().await.unwrap().0,
        "gone"
    );
    let at = format!(
        "/api/chats/{chat}/history?at={}&id={}",
        i64::MAX,
        Uuid::nil()
    );
    assert_eq!(client.get(&at).await.status, 404);
}

#[tokio::test]
async fn long_history_pages_exactly_once_and_large_messages_arrive_in_parts() {
    let (host, url) = started().await;
    let chat = host.chat().await;
    let big = "é\"\\\n😀".repeat(20_000);
    let mut expected = std::collections::BTreeSet::new();
    for n in 0..95 {
        let id = Uuid::new_v4();
        expected.insert(id.to_string());
        host.db
            .append_message(NewMessage {
                id,
                chat_id: chat,
                role: MessageRole::User,
                body: if n % 7 == 0 {
                    big.clone()
                } else {
                    format!("m{n}")
                },
                // Runs of equal timestamps.
                created_at: chrono_from(1_700_000_000_000 + n / 5),
            })
            .await
            .unwrap();
    }
    let mut client = paired(&host, &url).await;
    let mut events = client
        .stream(&format!("/api/stream?chat={chat}"))
        .await
        .unwrap();
    let (_, snapshot) = events.next().await.unwrap();
    let mut seen = Vec::new();
    let mut large = None;
    let mut page = snapshot["history"].clone();
    loop {
        let messages = page["messages"].as_array().unwrap();
        assert!(!messages.is_empty() && messages.len() <= PAGE_ROWS);
        assert!(page.to_string().len() < 600_000, "bounded page");
        for message in messages {
            seen.push(message["id"].as_str().unwrap().to_owned());
            if !message["more"].is_null() {
                large = Some(message.clone());
            }
        }
        let older = &page["older"];
        if older.is_null() {
            break;
        }
        let path = format!(
            "/api/chats/{chat}/history?at={}&id={}",
            older["at"],
            older["id"].as_str().unwrap()
        );
        page = client.get(&path).await.json();
    }
    assert_eq!(seen.len(), expected.len());
    assert_eq!(
        seen.into_iter().collect::<std::collections::BTreeSet<_>>(),
        expected
    );

    let large = large.unwrap();
    let mut text = large["text"].as_str().unwrap().to_owned();
    let mut next = large["more"].as_u64();
    while let Some(offset) = next {
        let path = format!(
            "/api/chats/{chat}/messages/{}?offset={offset}&markdown=true",
            large["id"].as_str().unwrap()
        );
        let part = client.get(&path).await.json();
        assert!(part["html"].as_str().is_some_and(|html| !html.is_empty()));
        text.push_str(part["text"].as_str().unwrap());
        next = part["more"].as_u64();
    }
    assert_eq!(text, big);
}

fn chrono_from(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap()
}

#[tokio::test]
async fn revocation_disabling_and_quitting_close_open_connections() {
    let (mut host, url) = started().await;
    let chat = host.chat().await;
    let run = host.send(chat, "busy").await;
    let client = paired(&host, &url).await;
    let mut kept = paired(&host, &url).await;
    let mut idle = client.stream("/api/stream").await.unwrap();
    let mut busy = client
        .stream(&format!("/api/stream?chat={chat}"))
        .await
        .unwrap();
    idle.next().await.unwrap();
    busy.next().await.unwrap();
    let devices = host.mobile.status().devices;
    host.mobile.revoke(devices[0].id).unwrap();
    run.events
        .send(ExecutionEvent::TextDelta("after revocation".into()))
        .unwrap();
    closed(&mut idle).await;
    timeout(Duration::from_secs(3), async {
        while let Some((_, data)) = busy.next().await {
            assert!(!data.to_string().contains("after revocation"));
        }
    })
    .await
    .unwrap();
    assert_eq!(client.stream("/api/stream").await.err(), Some(401));
    assert_eq!(kept.get("/api/session").await.status, 200);

    // A silent TCP peer holds up neither another handshake nor shutdown.
    let mut silent = TcpStream::connect(kept.address).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), kept.get("/api/health"))
            .await
            .unwrap()
            .status,
        200
    );
    let mut open = kept.stream("/api/stream").await.unwrap();
    open.next().await.unwrap();
    timeout(Duration::from_secs(2), host.mobile.stop())
        .await
        .unwrap();
    closed(&mut open).await;
    let mut byte = [0];
    assert!(matches!(
        timeout(Duration::from_secs(2), silent.read(&mut byte)).await,
        Ok(Ok(0) | Err(_))
    ));
    assert!(
        TcpStream::connect(kept.address).await.is_err(),
        "not listening"
    );
    assert_eq!(host.mobile.status().url, None);
    // The turn on the Mac is untouched.
    run.answer(" still finishes");
    host.finished(chat).await;

    // Paired devices survive a restart.
    let again = host.mobile.start().await.unwrap();
    let mut returned = Client::new(&again, &host.certificate);
    returned.cookies = kept.cookies.clone();
    assert_eq!(returned.get("/api/session").await.status, 200);
}

#[tokio::test]
async fn a_reader_that_stops_reading_is_dropped_and_the_turn_is_not_slowed() {
    let (mut host, url) = started().await;
    let chat = host.chat().await;
    let run = host.send(chat, "go").await;
    let client = paired(&host, &url).await;
    let mut stalled = client
        .stream(&format!("/api/stream?chat={chat}"))
        .await
        .unwrap();
    stalled.next().await.unwrap();
    // Far more than socket buffers hold, rewritten so each send is whole.
    let started = std::time::Instant::now();
    for n in 0..60 {
        run.events
            .send(ExecutionEvent::TextSnapshot(format!("{n}:").repeat(60_000)))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    run.answer(" final");
    host.finished(chat).await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "execution never waited"
    );
    // Reading would unblock the server, so stay silent past the ten second write deadline.
    tokio::time::sleep(Duration::from_secs(13)).await;
    closed(&mut stalled).await;
}

#[tokio::test]
async fn starting_reports_bind_conflicts_bad_setup_and_stays_off_until_asked() {
    let host = host().await;
    assert_eq!(host.mobile.status().url, None, "off by default");
    let url = host.mobile.start().await.unwrap();
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();

    let dir = host.temp.path().join("second");
    support::configure(&dir, "localhost", [127, 0, 0, 1].into(), port);
    let second = Mobile::new(dir.clone(), Arc::clone(&host.monitor));
    assert!(matches!(second.start().await, Err(StartError::Bind(..))));
    assert!(second.status().problem.is_some());

    support::configure(&dir, "localhost", [0, 0, 0, 0].into(), 0);
    assert!(matches!(second.start().await, Err(StartError::Config)));
    support::configure(&dir, "localhost", [192, 0, 2, 1].into(), 0);
    assert!(matches!(second.start().await, Err(StartError::Address(_))));
    std::fs::write(dir.join("key.pem"), "nonsense").unwrap();
    assert!(matches!(second.start().await, Err(StartError::Certificate)));
    let missing = Mobile::new(host.temp.path().join("none"), host.monitor.clone());
    assert!(matches!(
        missing.start().await,
        Err(StartError::NotSetUp(_))
    ));
}
