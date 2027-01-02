//! Linked chats end to end: scripted agents call the real tool server over HTTP with the token
//! their turn was given, and the real queue and SQLite store carry the chats and notes.
mod support;
pub mod tools;
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_database::SqliteChatStore;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::Run;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tools::{Setup, call_at, instructions, post, request, tool_names};
use uuid::Uuid;

async fn setup(enabled: bool) -> Setup {
    tools::setup(false, enabled).await
}

fn settings(mode: PermissionMode) -> ExecutionSettings {
    ExecutionSettings {
        provider: Provider::Codex,
        model: Some("test-model".into()),
        effort: Some("high".into()),
        plan_mode: false,
        permissions: [(Provider::Codex, mode)].into(),
    }
}

impl Setup {
    async fn chat(&self) -> Uuid {
        self.chats
            .create_chat_with_defaults(Some(settings(PermissionMode::Supervised)))
            .await
            .unwrap()
            .id
    }
    /// No further turn starts once the watcher has acted on everything so far.
    async fn no_run(&mut self) {
        self.watched.settled().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.watched.settled().await;
        assert!(self.runs.try_recv().is_err(), "no turn should start");
    }
    /// Start a turn in `chat` and return it, still running, to call tools from.
    async fn turn(&mut self, chat: Uuid, text: &str) -> Run {
        self.send(chat, text).await;
        let run = self.next_run().await;
        assert_eq!(run.chat(), chat);
        // Let the watcher act on the user's message, so a reset it causes cannot land later.
        loop {
            let event = self
                .next_event("the user's message should be published")
                .await;
            if let QueueEvent::Conversation(ConversationEvent::UserMessage(message)) = &event
                && message.chat_id == chat
                && message.body == text
            {
                break;
            }
        }
        self.watched.settled().await;
        run
    }
    /// Wait until no turn runs in `chats` and the watcher has acted on their ends.
    async fn finished(&mut self, chats: &[Uuid]) {
        self.watched.settled().await;
        loop {
            while let Ok(event) = self.watched.events.try_recv() {
                self.track(&event);
            }
            if chats.iter().all(|chat| !self.running.contains(chat)) {
                break;
            }
            self.next_event("the turn should finish").await;
        }
        self.watched.settled().await;
    }
}

/// Call a tool as the chat whose turn this is, with the token that turn was given.
async fn call(run: &Run, tool: &str, arguments: Value) -> (String, bool) {
    let endpoint = run.request.linked_chats.as_ref().expect("tools offered");
    call_at(endpoint, tool, arguments).await
}

fn id_in(text: &str) -> Uuid {
    let start = text.find('(').unwrap() + 1;
    Uuid::parse_str(&text[start..start + 36]).unwrap()
}

async fn wakeups(db: &SqliteChatStore, child: Uuid) -> u32 {
    db.link_of_child(child)
        .await
        .unwrap()
        .unwrap()
        .automatic_wakeups
}

#[tokio::test]
async fn tools_are_offered_only_while_the_setting_is_on() {
    let mut off = setup(false).await;
    let chat = off.chat().await;
    let run = off.turn(chat, "hello").await;
    assert_eq!(run.request.linked_chats, None);
    run.answer("hi");

    let mut on = setup(true).await;
    let chat = on.chat().await;
    let run = on.turn(chat, "hello").await;
    let endpoint = run.request.linked_chats.clone().unwrap();
    assert!(endpoint.url.starts_with("http://127.0.0.1:"));
    assert_eq!(
        tool_names(&run).await,
        [
            "start_chat",
            "send_message",
            "list_linked_chats",
            "read_linked_chat",
            "read_chat_history",
            "ask_chat"
        ]
    );
    let told = instructions(&run)
        .await
        .expect("a parent is told about start_chat");
    assert!(told.contains("call start_chat"), "{told}");
    assert!(told.contains("read_chat_history"), "{told}");
    // Turning it off later refuses calls from turns that were offered the tools, and stops
    // the instructions.
    on.db
        .save_app_settings(&AppSettings::default())
        .await
        .unwrap();
    let (text, error) = call(&run, "list_linked_chats", json!({})).await;
    assert!(error && text.contains("turned off"), "{text}");
    assert_eq!(instructions(&run).await, None);
    run.answer("hi");
}

#[tokio::test]
async fn requests_need_the_chat_token_a_loopback_host_and_no_origin() {
    let mut s = setup(true).await;
    let chat = s.chat().await;
    let run = s.turn(chat, "hello").await;
    let endpoint = run.request.linked_chats.clone().unwrap();
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}});
    let (status, reply) = post(&endpoint, Some(&endpoint.token), &initialize, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(post(&endpoint, None, &initialize, &[]).await.0, 401);
    assert_eq!(
        post(&endpoint, Some("not-a-token"), &initialize, &[])
            .await
            .0,
        401
    );
    let other = &format!("{}x", endpoint.token);
    assert_eq!(post(&endpoint, Some(other), &initialize, &[]).await.0, 401);
    assert_eq!(
        post(
            &endpoint,
            Some(&endpoint.token),
            &initialize,
            &[("Host", "evil.example:80")]
        )
        .await
        .0,
        403
    );
    assert_eq!(
        post(
            &endpoint,
            Some(&endpoint.token),
            &initialize,
            &[("Origin", "https://evil.example")]
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request(&endpoint, "GET", Some(&endpoint.token), None, &[])
            .await
            .0,
        405
    );
    // A caller without a token is turned away on the head alone; the body is never awaited.
    let address = endpoint
        .url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!(
                "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                4 * 1024 * 1024
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut reply))
        .await
        .expect("answered without the body")
        .unwrap();
    assert!(reply.starts_with("HTTP/1.1 401"), "{reply}");
    let notification = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    assert_eq!(
        post(&endpoint, Some(&endpoint.token), &notification, &[])
            .await
            .0,
        202
    );
    let batch = json!([notification, {"jsonrpc":"2.0","id":"a","method":"ping"}]);
    let (status, reply) = post(&endpoint, Some(&endpoint.token), &batch, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(reply, json!([{"jsonrpc":"2.0","id":"a","result":{}}]));
    run.answer("hi");
}

#[tokio::test]
async fn a_started_chat_inherits_the_parent_and_its_answer_wakes_the_parent() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let mut preferences = s.db.preferences(parent).await.unwrap();
    preferences.execution = settings(PermissionMode::AcceptEdits);
    s.db.save_preferences(parent, &preferences).await.unwrap();
    // A higher default for new chats does not raise the child's permissions.
    s.db.save_app_settings(&AppSettings {
        linked_chats_enabled: true,
        default_execution: Some(settings(PermissionMode::FullAccess)),
        ..Default::default()
    })
    .await
    .unwrap();

    let run = s.turn(parent, "Delegate the haiku").await;
    let (text, error) = call(
        &run,
        "start_chat",
        json!({"brief":"Write a haiku about Rust.","title":"Haiku"}),
    )
    .await;
    assert!(!error, "{text}");
    assert!(text.contains("End your turn"), "{text}");
    let child = id_in(&text);
    let LinkedChatEvent::Started {
        chat, preferences, ..
    } = s.started.recv().await.unwrap();
    assert_eq!(chat.id, child);
    assert_eq!(chat.title, "Haiku");
    assert_eq!(preferences.execution.model.as_deref(), Some("test-model"));
    assert_eq!(preferences.execution.effort.as_deref(), Some("high"));
    assert_eq!(
        preferences.execution.permission_mode(),
        PermissionMode::AcceptEdits
    );
    let child_run = s.next_run().await;
    assert_eq!(child_run.chat(), child);
    assert_eq!(child_run.request.prompt, "Write a haiku about Rust.");
    run.answer("Started a chat for it.");
    s.finished(&[parent]).await;

    // The child is a child: no start_chat, and refused if called anyway.
    assert!(!tool_names(&child_run).await.contains(&"start_chat".into()));
    assert_eq!(
        instructions(&child_run).await,
        None,
        "a child starts no chats"
    );
    let (text, error) = call(
        &child_run,
        "start_chat",
        json!({"brief":"More","title":"More"}),
    )
    .await;
    assert!(error && text.contains("cannot start chats"), "{text}");
    let (text, _) = call(&child_run, "list_linked_chats", json!({})).await;
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed[0]["relation"], "parent");
    assert_eq!(listed[0]["chat_id"], parent.to_string());

    let answer = format!("Ferris scuttles on{}", " and on".repeat(100));
    child_run.answer(&answer);
    let woken = s.next_run().await;
    assert_eq!(woken.chat(), parent);
    let (header, rest) = woken.request.prompt.split_once('\n').unwrap();
    assert_eq!(
        header,
        format!("[Linked chat \"Haiku\" ({child}) finished a turn: completed]")
    );
    let (author, excerpt) = rest.split_once('\n').unwrap();
    assert_eq!(author, NOTE_AUTHOR);
    assert_eq!(excerpt.chars().count(), NOTE_EXCERPT_CHARS + 1);
    assert!(answer.starts_with(excerpt.trim_end_matches('…')));
    let (text, error) = call(&woken, "read_linked_chat", json!({"chat_id": child})).await;
    assert!(!error && text.ends_with(&answer), "{text}");
    let (text, _) = call(&woken, "list_linked_chats", json!({})).await;
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed[0]["state"], "idle");
    assert_eq!(listed[0]["relation"], "child");
    woken.answer("Thanks");
    assert_eq!(wakeups(&s.db, child).await, 1);
}

#[tokio::test]
async fn start_chat_follows_plan_mode_limits_and_named_models() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "Plan first").await;
    // Plan mode is read when the call arrives.
    let mut preferences = s.db.preferences(parent).await.unwrap();
    preferences.execution.plan_mode = true;
    s.db.save_preferences(parent, &preferences).await.unwrap();
    let (text, error) = call(&run, "start_chat", json!({"brief":"b","title":"t"})).await;
    assert!(error && text.contains("Plan mode"), "{text}");
    preferences.execution.plan_mode = false;
    s.db.save_preferences(parent, &preferences).await.unwrap();

    for (arguments, expected) in [
        (json!({"brief":" ","title":"t"}), "Write a brief"),
        (json!({"brief":"b"}), "title is required"),
        (
            json!({"brief":"b","title":"t","model":"missing"}),
            "not available",
        ),
        (json!({"brief":"b","title":"t","effort":"max"}), "Effort"),
        (
            json!({"brief":"b","title":"t","provider":"fixture-unknown"}),
            "Unknown provider",
        ),
        (
            json!({"brief":"b","title":"t","provider":"gemini"}),
            "Gemini is turned off",
        ),
    ] {
        let (text, error) = call(&run, "start_chat", arguments).await;
        assert!(error && text.contains(expected), "{expected}: {text}");
    }
    let (text, error) = call(
        &run,
        "start_chat",
        json!({"brief":"b","title":"Other","model":"other-model"}),
    )
    .await;
    assert!(!error, "{text}");
    let LinkedChatEvent::Started { preferences, .. } = s.started.recv().await.unwrap();
    assert_eq!(preferences.execution.model.as_deref(), Some("other-model"));
    assert_eq!(preferences.execution.effort.as_deref(), Some("medium"));
    for title in ["Two", "Three"] {
        let (text, error) = call(&run, "start_chat", json!({"brief":"b","title":title})).await;
        assert!(!error, "{text}");
    }
    let (text, error) = call(&run, "start_chat", json!({"brief":"b","title":"Four"})).await;
    assert!(error && text.contains("3 linked chats running"), "{text}");
    // A finished child no longer counts.
    let first = s.next_run().await;
    let first_chat = first.chat();
    first.answer("done");
    s.finished(&[first_chat]).await;
    let (text, error) = call(&run, "start_chat", json!({"brief":"b","title":"Four"})).await;
    assert!(!error, "{text}");
}

#[tokio::test]
async fn linked_messages_accept_ids_and_titles_and_refuse_unlinked_targets() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let stranger = s.chat().await;
    let run = s.turn(parent, "go").await;
    for (tool, arguments) in [
        ("send_message", json!({"chat_id": stranger, "message":"hi"})),
        ("read_linked_chat", json!({"chat_id": parent})),
        ("read_linked_chat", json!({"chat_id": "not-an-id"})),
    ] {
        let (text, error) = call(&run, tool, arguments).await;
        assert!(error, "{tool}: {text}");
    }
    let (text, _) = call(&run, "start_chat", json!({"brief":"b","title":"Kid"})).await;
    let child = id_in(&text);
    run.answer("ok");
    let child_run = s.next_run().await;
    // The child messages its parent: that wakes the parent, and no finish note follows.
    let (text, error) = call(
        &child_run,
        "send_message",
        json!({"chat_id": parent, "message":"Which file?"}),
    )
    .await;
    assert!(!error, "{text}");
    let asked = s.next_run().await;
    assert_eq!(asked.chat(), parent);
    assert_eq!(
        asked.request.prompt,
        format!("[Message from linked chat \"Kid\" ({child})]\n{MESSAGE_AUTHOR}\nWhich file?")
    );
    child_run.answer("Waiting for an answer");
    s.finished(&[child]).await;
    let (text, error) = call(
        &asked,
        "send_message",
        json!({"chat_id": " kid ", "message":"haiku.txt"}),
    )
    .await;
    assert!(!error, "{text}");
    asked.answer("Answered");
    let child_run = s.next_run().await;
    assert_eq!(child_run.chat(), child);
    assert!(child_run.request.prompt.ends_with("\nhaiku.txt"));
    // A reply to the parent's message wakes it with the usual note.
    child_run.answer("Wrote haiku.txt");
    let woken = s.next_run().await;
    assert_eq!(woken.chat(), parent);
    assert!(woken.request.prompt.contains(&format!(
        "finished a turn: completed]\n{NOTE_AUTHOR}\nWrote haiku.txt"
    )));
    woken.answer("ok");
    s.finished(&[parent]).await;
    assert_eq!(wakeups(&s.db, child).await, 2);
}

#[tokio::test]
async fn user_driven_and_stopped_turns_do_not_wake_the_parent() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    let (text, _) = call(&run, "start_chat", json!({"brief":"b","title":"Kid"})).await;
    let child = id_in(&text);
    run.answer("ok");
    s.next_run().await.answer("first");
    s.next_run().await.answer("noted");
    s.finished(&[parent, child]).await;

    // The user writes in the child.
    s.turn(child, "a question of my own").await.answer("mine");
    s.no_run().await;

    // The parent asks, then the user stops the child.
    let run = s.turn(parent, "ask again").await;
    call(
        &run,
        "send_message",
        json!({"chat_id": child, "message":"more"}),
    )
    .await;
    run.answer("asked");
    let child_run = s.next_run().await;
    assert_eq!(child_run.chat(), child);
    let entry = s.db.queue(child).await.unwrap().entries[0].id;
    s.queue.stop(child, entry);
    s.no_run().await;
    assert!(child_run.finish.is_closed(), "the turn was stopped");
}

#[tokio::test]
async fn notes_wait_together_while_the_parent_works() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    for title in ["One", "Two"] {
        call(&run, "start_chat", json!({"brief":title,"title":title})).await;
    }
    let mut children = Vec::new();
    for _ in 0..2 {
        let child = s.next_run().await;
        children.push(child.chat());
        let done = format!("{} done", child.request.prompt);
        child.answer(&done);
    }
    s.finished(&children).await;
    // Still in the parent's first turn: both notes wait in one queued message.
    let queue = s.db.queue(parent).await.unwrap();
    let waiting = queue
        .entries
        .iter()
        .filter(|entry| entry.state == "pending");
    assert_eq!(waiting.count(), 1, "{queue:?}");
    // The view can tell the waiting entry is a note without reading its text.
    let note = queue.entries.iter().find(|e| e.state == "pending").unwrap();
    assert_eq!(
        queue.origins.get(&note.id),
        Some(&smaller_talk_domain::OriginKind::Note)
    );
    assert!(note.draft.text.starts_with("[Linked chat \""), "{note:?}");
    run.answer("ok");
    let woken = s.next_run().await;
    assert_eq!(woken.chat(), parent);
    let prompt = &woken.request.prompt;
    assert_eq!(prompt.matches("\n\n[Linked chat ").count(), 1, "{prompt}");
    assert!(
        prompt.contains("\"One\"") && prompt.contains("One done"),
        "{prompt}"
    );
    assert!(
        prompt.contains("\"Two\"") && prompt.contains("Two done"),
        "{prompt}"
    );
    woken.answer("ok");
    s.no_run().await;
}

#[tokio::test]
async fn wakeups_stop_at_the_cap_until_the_user_writes() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    let (text, _) = call(&run, "start_chat", json!({"brief":"b","title":"Kid"})).await;
    let child = id_in(&text);
    run.answer("ok");
    s.finished(&[parent]).await;
    sqlx::query("UPDATE chat_links SET automatic_wakeups = ?")
        .bind(MAX_AUTOMATIC_WAKEUPS - 1)
        .execute(s.db.pool())
        .await
        .unwrap();
    s.next_run().await.answer("tenth");
    let woken = s.next_run().await;
    assert!(woken.request.prompt.ends_with(WAKEUPS_PAUSED_NOTE));
    call(
        &woken,
        "send_message",
        json!({"chat_id": child, "message":"again"}),
    )
    .await;
    woken.answer("ok");
    s.next_run().await.answer("eleventh");
    s.no_run().await;
    assert_eq!(wakeups(&s.db, child).await, MAX_AUTOMATIC_WAKEUPS);

    // The child cannot message past the cap either.
    let child_turn = s.turn(child, "user asks the child").await;
    let (text, error) = call(
        &child_turn,
        "send_message",
        json!({"chat_id": parent, "message":"hello"}),
    )
    .await;
    assert!(error && text.contains("Wait for the user"), "{text}");
    child_turn.answer("ok");
    s.no_run().await;

    // A message the user writes in the parent resets the count; a note does not.
    s.turn(parent, "carry on").await.answer("ok");
    s.finished(&[parent]).await;
    assert_eq!(wakeups(&s.db, child).await, 0);
}

#[tokio::test]
async fn an_archived_parent_gets_no_note() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    call(&run, "start_chat", json!({"brief":"b","title":"Kid"})).await;
    let child_run = s.next_run().await;
    run.answer("ok");
    s.finished(&[parent]).await;
    s.queue.set_archived(parent, true).await.unwrap();
    child_run.answer("done");
    s.no_run().await;
    assert!(s.db.queue(parent).await.unwrap().entries.is_empty());
}

#[tokio::test]
async fn reads_and_notes_use_the_original_answer_not_its_shortened_variant() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    let (text, _) = call(&run, "start_chat", json!({"brief":"b","title":"Kid"})).await;
    let child = id_in(&text);
    run.answer("ok");
    let long = "x".repeat(READ_ANSWER_BYTES + 10);
    s.next_run().await.answer(&long);
    let woken = s.next_run().await;
    let message =
        s.db.list_messages(child)
            .await
            .unwrap()
            .into_iter()
            .rfind(|m| m.role == MessageRole::Assistant)
            .unwrap();
    s.db.save_variant(&ResponseVariant {
        message_id: message.id,
        source_hash: "hash".into(),
        provider: Provider::Codex,
        model: "test-model".into(),
        prompt_version: 1,
        text: "short".into(),
    })
    .await
    .unwrap();
    let (text, error) = call(&woken, "read_linked_chat", json!({"chat_id": child})).await;
    assert!(!error);
    assert!(text.contains("cut at 16 KiB"), "{}", &text[..100]);
    assert!(text.ends_with(&"x".repeat(READ_ANSWER_BYTES)));
    assert!(!text.contains("short"));
    woken.answer("ok");
}

#[tokio::test]
async fn deleting_a_chat_ends_its_running_turn_first() {
    let mut s = setup(true).await;
    let chat = s.chat().await;
    let run = s.turn(chat, "long work").await;
    tokio::time::timeout(Duration::from_secs(5), s.queue.delete_chat(chat))
        .await
        .expect("the turn is stopped, not waited for")
        .unwrap();
    assert!(run.finish.is_closed(), "the turn was cancelled");
    assert_eq!(s.db.find_chat(chat).await.unwrap(), None);
    // Deleting an idle chat still works.
    let idle = s.chat().await;
    s.queue.delete_chat(idle).await.unwrap();
    assert_eq!(s.db.find_chat(idle).await.unwrap(), None);
}

#[tokio::test]
async fn an_undelivered_message_or_note_gives_its_wakeup_back() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    let (text, _) = call(&run, "start_chat", json!({"brief":"b","title":"Kid"})).await;
    let child = id_in(&text);
    let child_run = s.next_run().await;
    // The parent is still working, so its queue fills up.
    let mut queued = 0;
    while s
        .queue
        .enqueue(EnqueueInput {
            chat_id: parent,
            draft: Draft {
                text: "more".into(),
                ..Default::default()
            },
        })
        .await
        .is_ok()
    {
        queued += 1;
        assert!(queued <= MAX_QUEUED_MESSAGES, "the queue should fill");
    }
    let (text, error) = call(
        &child_run,
        "send_message",
        json!({"chat_id": parent, "message":"hello"}),
    )
    .await;
    assert!(error, "{text}");
    assert_eq!(wakeups(&s.db, child).await, 0);
    // The message was not delivered, so the finish note is still sent; it is dropped too.
    child_run.answer("done");
    s.finished(&[child]).await;
    assert_eq!(wakeups(&s.db, child).await, 0);
    drop(run);
}

#[tokio::test]
async fn a_start_chat_approval_names_the_provider_and_model_the_chat_would_get() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let run = s.turn(parent, "go").await;
    let ask = |id: &str, model: Option<&str>| Interaction {
        id: id.into(),
        title: "Codex needs approval".into(),
        kind: InteractionKind::Approval(ApprovalPresentation {
            action: ApprovalAction::Tool,
            fields: vec![],
            explanation: None,
            raw_arguments: "{}".into(),
            allow_label: "Approve once".into(),
            linked_chat: Some(Box::new(LinkedChatPreview {
                title: "Write fizzbuzz.py".into(),
                brief: "Write it.".into(),
                tool: "start_chat".into(),
                server: "smaller_talk_chats".into(),
                requested_model: model.map(str::to_owned),
                ..Default::default()
            })),
        }),
        deferred: false,
    };
    let mut shown = Vec::new();
    for (id, model) in [("default", None), ("named", Some("other-model"))] {
        run.events
            .send(ExecutionEvent::Interaction(ask(id, model)))
            .unwrap();
        let preview = loop {
            let event = s.next_event("the approval should be shown").await;
            if let QueueEvent::Conversation(ConversationEvent::Interaction { interaction, .. }) =
                event
                && let InteractionKind::Approval(presentation) = interaction.kind
            {
                break presentation.linked_chat.unwrap();
            }
        };
        shown.push((preview.provider_label, preview.model_label));
    }
    // The parent's own model by default, and the label rather than the id when one is named.
    assert_eq!(
        shown,
        [
            (Some("Codex".into()), Some("Test".into())),
            (Some("Codex".into()), Some("Other".into()))
        ]
    );
    drop(run);
}

impl Setup {
    async fn named(&self, title: &str) -> Uuid {
        let id = self.chat().await;
        sqlx::query("UPDATE chats SET title = ? WHERE id = ?")
            .bind(title)
            .bind(id.to_string())
            .execute(self.db.pool())
            .await
            .unwrap();
        id
    }
    /// Call `ask_chat` from `run`, up to the card it shows.
    async fn ask(&mut self, run: &Run, title: &str) -> (Interaction, Asking) {
        let arguments = json!({"title": title, "question": " Why SQLite? "});
        let (card, asking) = self.request_card(run, "ask_chat", arguments).await;
        assert!(card.deferred, "a card that outlives its turn");
        (card, asking)
    }

    async fn request_card(
        &mut self,
        run: &Run,
        tool: &'static str,
        arguments: serde_json::Value,
    ) -> (Interaction, Asking) {
        let endpoint = run.request.linked_chats.clone().unwrap();
        let asking = tokio::spawn(async move { call_at(&endpoint, tool, arguments).await });
        loop {
            let event = self.next_event("a card should be shown").await;
            if let QueueEvent::Conversation(ConversationEvent::Interaction {
                interaction, ..
            }) = event
            {
                return (interaction, asking);
            }
        }
    }
    /// Answer the card as the window does: to the app, whether or not the turn is still running.
    fn respond(&self, chat: Uuid, card: &Interaction, approved: bool) {
        self.approvals.answer(
            chat,
            &InteractionResponse {
                id: card.id.clone(),
                approved,
                answers: Default::default(),
                elicitation: None,
            },
        );
    }
    /// The user approves `card`; returns once its question is queued.
    async fn approve(&self, chat: Uuid, card: &Interaction) {
        let count = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM message_origins WHERE kind = 'question'",
            )
            .fetch_one(self.db.pool())
            .await
            .unwrap()
        };
        let before = count().await;
        self.respond(chat, card, true);
        tokio::time::timeout(Duration::from_secs(5), async {
            while count().await == before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the approved question should be queued");
    }
    /// The error shown in `chat`, once there is one.
    async fn failure(&mut self, chat: Uuid) -> String {
        loop {
            let event = self.next_event("an error should be shown").await;
            if let QueueEvent::Error(id, error) = event
                && id == chat
            {
                return error.to_string();
            }
        }
    }
    /// `from` asks the chat titled `title` and the user approves.
    async fn asked(&mut self, from: &Run, title: &str) {
        let (card, asking) = self.ask(from, title).await;
        let (text, error) = asking.await.unwrap();
        assert!(!error && text.contains("is now shown"), "{text}");
        self.approve(from.chat(), &card).await;
    }
}

type Asking = tokio::task::JoinHandle<(String, bool)>;

#[tokio::test]
async fn an_asked_chat_answers_once_and_only_the_answer_comes_back() {
    let mut s = setup(true).await;
    let a = s.named("Chat A").await;
    let b = s.named("Chat B").await;
    let unrelated = s.turn(a, "unrelated work").await;
    let run = s.turn(b, "Ask Chat A why it chose SQLite.").await;
    let (card, asking) = s.ask(&run, &a.to_string()).await;
    let InteractionKind::Approval(shown) = &card.kind else {
        panic!("an approval: {card:?}");
    };
    let fields: Vec<_> = shown
        .fields
        .iter()
        .map(|f| (f.label.as_str(), f.value.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            ("From", "Chat B"),
            ("To", "Chat A"),
            ("Provider", "Codex"),
            ("Project", "The folder Smaller Talk was launched in"),
            ("Question", "Why SQLite?"),
        ]
    );
    let (text, error) = asking.await.unwrap();
    assert!(
        !error
            && text.contains(&a.to_string())
            && text.contains("Do not say the question was sent"),
        "{text}"
    );
    s.approve(b, &card).await;
    run.answer("Asked.");
    s.finished(&[b]).await;

    // The question waits behind A's own work, and cannot be steered into it.
    let entry = s.db.queue(a).await.unwrap().entries.last().unwrap().id;
    unrelated
        .events
        .send(ExecutionEvent::SteeringAvailable(true))
        .unwrap();
    loop {
        let event = s.next_event("steering should be offered").await;
        if matches!(
            event,
            QueueEvent::Conversation(ConversationEvent::SteeringAvailable { .. })
        ) {
            break;
        }
    }
    s.queue.steer(SteerQueueInput {
        chat_id: a,
        entry_id: entry,
    });
    loop {
        let event = s.next_event("steering should be refused").await;
        if let QueueEvent::Error(chat, error) = event {
            assert!(
                chat == a && error.to_string().contains("own turn"),
                "{error}"
            );
            break;
        }
    }
    s.no_run().await;
    unrelated.answer("unrelated result");

    let answering = s.next_run().await;
    assert_eq!(answering.chat(), a);
    assert_eq!(
        answering.request.prompt,
        chat_question("Chat B", b, "Why SQLite?")
    );
    answering.answer("It is one file.");
    let woken = s.next_run().await;
    assert_eq!(woken.chat(), b);
    assert_eq!(
        woken.request.prompt,
        chat_answer("Chat A", a, QuestionReply::Answer("It is one file."))
    );
    // Asking did not grant read access. Each read needs its own decision.
    let (card, reading) = s
        .request_card(&woken, "read_linked_chat", json!({"chat_id": "chat a"}))
        .await;
    assert!(!card.deferred);
    let InteractionKind::Approval(shown) = &card.kind else {
        panic!("expected approval")
    };
    assert!(shown.fields[0].value.contains(&a.to_string()));
    assert!(shown.fields[1].value.contains(&b.to_string()));
    s.respond(b, &card, true);
    let (text, error) = reading.await.unwrap();
    assert!(!error && text.contains("It is one file."), "{text}");
    let (card, reading) = s
        .request_card(&woken, "read_linked_chat", json!({"chat_id": a}))
        .await;
    s.respond(b, &card, false);
    let (text, error) = reading.await.unwrap();
    assert!(
        error && text.contains("declined") && !text.contains("It is one file."),
        "{text}"
    );
    assert_eq!(s.db.link_of_child(a).await.unwrap(), None);
    assert_eq!(s.db.link_of_child(b).await.unwrap(), None);
    woken.answer("Chat A chose it because it is one file.");
    s.no_run().await;
    let again = s.turn(a, "carry on").await;
    let (card, reading) = s
        .request_card(&again, "read_linked_chat", json!({"chat_id": b}))
        .await;
    s.queue.set_archived(b, true).await.unwrap();
    s.respond(a, &card, true);
    let (text, error) = reading.await.unwrap();
    assert!(error && text.contains("archived"), "{text}");
    again.answer("ok");
    s.no_run().await;
}

#[tokio::test]
async fn a_question_is_refused_or_declined_without_sending() {
    let mut s = setup(true).await;
    let a = s.named("Chat A").await;
    let b = s.named("Chat B").await;
    s.named("Twin").await;
    s.named("twin ").await;
    let run = s.turn(b, "go").await;
    for (title, question, expected) in [
        ("Chat A", "  ", "empty"),
        ("Chat", "q", "No single chat"),
        ("Twin", "q", "No single chat"),
        ("chat b", "q", "That is this chat"),
    ] {
        let (text, error) =
            call(&run, "ask_chat", json!({"title":title,"question":question})).await;
        assert!(error && text.contains(expected), "{expected}: {text}");
        assert!(
            !text.contains("Chat A"),
            "no other chats are listed: {text}"
        );
    }
    // Declined: nothing is sent, and the chat is not told.
    let (card, asking) = s.ask(&run, "  chat a ").await;
    asking.await.unwrap();
    s.respond(b, &card, false);

    // Archived while the card was open.
    let (card, asking) = s.ask(&run, "Chat A").await;
    asking.await.unwrap();
    s.queue.set_archived(a, true).await.unwrap();
    s.respond(b, &card, true);
    assert!(s.failure(b).await.contains("archived or deleted"));
    s.queue.set_archived(a, false).await.unwrap();

    // Turned off while the card was open.
    let (card, asking) = s.ask(&run, "Chat A").await;
    asking.await.unwrap();
    s.db.save_app_settings(&AppSettings::default())
        .await
        .unwrap();
    s.respond(b, &card, true);
    assert!(s.failure(b).await.contains("turned off"));
    assert!(s.db.queue(a).await.unwrap().entries.is_empty());
    run.answer("ok");
    s.no_run().await;
}

#[tokio::test]
async fn a_mixed_failed_or_stopped_answer_shares_no_text() {
    let mut s = setup(true).await;
    let a = s.named("Chat A").await;
    let b = s.named("Chat B").await;

    let run = s.turn(b, "go").await;
    s.asked(&run, "Chat A").await;
    run.answer("asked");
    let answering = s.next_run().await;
    answering
        .events
        .send(ExecutionEvent::QuestionAnswered("a private aside".into()))
        .unwrap();
    answering.answer("private answer");
    let woken = s.next_run().await;
    assert!(woken.request.prompt.contains("Other messages joined"));
    assert!(!woken.request.prompt.contains("private"));

    s.asked(&woken, "Chat A").await;
    woken.answer("asked");
    let answering = s.next_run().await;
    drop(answering.events);
    answering.finish.send(Err("secret failure".into())).unwrap();
    let woken = s.next_run().await;
    assert!(woken.request.prompt.contains("failed before it answered"));
    assert!(!woken.request.prompt.contains("secret"));
    woken.answer("ok");
    s.finished(&[a, b]).await;

    // Resuming sends the failed question again, and its answer then comes back.
    s.queue.resume(a);
    let retried = s.next_run().await;
    assert_eq!(retried.chat(), a);
    retried.answer("second try");
    let woken = s.next_run().await;
    assert!(woken.request.prompt.ends_with("\nsecond try"));
    woken.answer("ok");
    s.finished(&[a, b]).await;

    let run = s.turn(b, "again").await;
    s.asked(&run, "Chat A").await;
    run.answer("asked");
    let answering = s.next_run().await;
    assert_eq!(answering.chat(), a);
    let entry = s.db.queue(a).await.unwrap().entries[0].id;
    s.queue.stop(a, entry);
    s.no_run().await;
}

#[tokio::test]
async fn retrying_a_steered_question_shares_neither_attempt() {
    let mut s = setup(true).await;
    let a = s.named("Chat A").await;
    let b = s.named("Chat B").await;
    let run = s.turn(b, "go").await;
    s.asked(&run, "Chat A").await;
    run.answer("asked");

    let Run { events, finish, .. } = s.next_run().await;
    events
        .send(ExecutionEvent::TextDelta("private segment".into()))
        .unwrap();
    let steer = SteerInput {
        id: Uuid::new_v4(),
        prompt: "private steer".into(),
        attachments: vec![],
        skills: vec![],
    };
    events.send(ExecutionEvent::InputAccepted(steer)).unwrap();
    drop(events);
    finish.send(Err("failed".into())).unwrap();
    s.next_run().await.answer("ok");
    s.finished(&[a, b]).await;

    s.queue.resume(a);
    s.next_run().await.answer("private retry");
    let status = s.next_run().await;
    assert_eq!(status.chat(), b);
    assert!(status.request.prompt.contains("Other messages joined"));
    assert!(!status.request.prompt.contains("private"));
    status.answer("ok");
}

#[tokio::test]
async fn an_answer_is_dropped_for_an_archived_asker_or_with_the_tools_off() {
    let mut s = setup(true).await;
    s.named("Chat A").await;
    let b = s.named("Chat B").await;
    let run = s.turn(b, "go").await;
    s.asked(&run, "Chat A").await;
    run.answer("asked");
    let answering = s.next_run().await;
    s.finished(&[b]).await;
    s.queue.set_archived(b, true).await.unwrap();
    answering.answer("late");
    s.no_run().await;
    assert!(s.db.queue(b).await.unwrap().entries.is_empty());

    s.queue.set_archived(b, false).await.unwrap();
    let run = s.turn(b, "again").await;
    s.asked(&run, "Chat A").await;
    run.answer("asked");
    let answering = s.next_run().await;
    s.db.save_app_settings(&AppSettings::default())
        .await
        .unwrap();
    answering.answer("late");
    s.no_run().await;
    assert!(s.db.queue(b).await.unwrap().entries.is_empty());
}

#[tokio::test]
async fn a_queued_question_keeps_its_sender_across_a_restart() {
    let mut s = setup(true).await;
    let a = s.named("Chat A").await;
    let b = s.named("Chat B").await;
    // Never finished: it is still running when the app goes away.
    let _unrelated = s.turn(a, "unrelated work").await;
    let run = s.turn(b, "go").await;
    s.asked(&run, "Chat A").await;
    run.answer("asked");
    s.finished(&[b]).await;

    s.db.recover_queues().await.unwrap();
    let mut next = tools::open_app(s.temp.clone(), false, true).await;
    // The interrupted work is for the user to retry or remove; the question waits behind it.
    let interrupted = next.db.queue(a).await.unwrap().entries[0].id;
    next.queue.remove(RemoveQueueInput {
        chat_id: a,
        entry_id: interrupted,
    });
    next.queue.resume(a);
    let answering = next.next_run().await;
    assert_eq!(answering.chat(), a);
    answering.answer("It is one file.");
    let woken = next.next_run().await;
    assert_eq!(woken.chat(), b);
    assert_eq!(
        woken.request.prompt,
        chat_answer("Chat A", a, QuestionReply::Answer("It is one file."))
    );
}

#[tokio::test]
async fn a_delayed_turn_lookup_includes_steering_and_stops_before_the_next_turn() {
    let s = setup(true).await;
    let chat = s.chat().await;
    let id = Uuid::from_u128;
    // All rows tie on time, so transcript order depends on the message ID.
    for (n, body) in ["ask", "partial", "steer", "reply", "later", "private"]
        .into_iter()
        .enumerate()
    {
        s.db.append_message(NewMessage {
            id: id(n as u128 + 1),
            chat_id: chat,
            role: if n % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            body: body.into(),
            created_at: chrono::DateTime::UNIX_EPOCH,
        })
        .await
        .unwrap();
    }
    s.db.save_final_answer(&FinalAnswer {
        message_id: id(4),
        text: "original".into(),
    })
    .await
    .unwrap();
    assert_eq!(
        s.db.turn_answer(chat, &[id(1), id(3)])
            .await
            .unwrap()
            .as_deref(),
        Some("original")
    );
    assert_eq!(
        s.db.turn_answer(chat, &[id(1)]).await.unwrap().as_deref(),
        Some("partial")
    );
    assert_eq!(s.db.turn_answer(chat, &[id(7)]).await.unwrap(), None);
    assert_eq!(
        s.db.latest_answer(chat).await.unwrap().as_deref(),
        Some("private")
    );
}

/// Every page of a linked chat's history, and the entries of all of them in order.
async fn history(run: &Run, chat: Uuid) -> (usize, Vec<Value>) {
    let (mut pages, mut entries, mut cursor) = (0, Vec::new(), Value::Null);
    loop {
        let mut arguments = json!({"chat_id": chat});
        if !cursor.is_null() {
            arguments["cursor"] = cursor;
        }
        let (text, error) = call(run, "read_chat_history", arguments).await;
        assert!(!error, "{text}");
        let page: Value = serde_json::from_str(&text).unwrap();
        pages += 1;
        entries.extend(page["messages"].as_array().unwrap().clone());
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            return (pages, entries);
        }
    }
}

async fn save(db: &SqliteChatStore, chat: Uuid, id: u128, role: MessageRole, body: &str, at: i64) {
    db.append_message(NewMessage {
        id: Uuid::from_u128(id),
        chat_id: chat,
        role,
        body: body.into(),
        created_at: chrono::DateTime::from_timestamp_millis(at).unwrap(),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn history_returns_every_message_in_order_with_partial_and_long_replies_whole() {
    let mut s = setup(true).await;
    let parent = s.chat().await;
    let other = s.chat().await;
    let run = s.turn(parent, "go").await;
    let (text, _) = call(&run, "start_chat", json!({"brief":"brief","title":"Kid"})).await;
    let child = id_in(&text);
    run.answer("ok");
    let long = format!(
        "{}é🦀{}",
        "x".repeat(HISTORY_PAGE_BYTES - 1),
        "\n\"y".repeat(9000)
    );
    s.next_run().await.answer(&long);
    let woken = s.next_run().await;
    s.finished(&[child]).await;

    // A turn that fails part way keeps its partial reply.
    s.send(child, "again").await;
    let failing = s.next_run().await;
    let Run { events, finish, .. } = failing;
    events
        .send(ExecutionEvent::TextDelta("half a rep".into()))
        .unwrap();
    // The turn ends once the provider's event stream closes.
    drop(events);
    finish.send(Err("lost".into())).unwrap();
    s.finished(&[child]).await;

    // Tied timestamps across a page boundary order by id; a follow-up is still unanswered;
    // another chat's messages never appear.
    let later = chrono::Utc::now().timestamp_millis() + 60_000;
    for n in (1..=60u128).rev() {
        let role = if n % 2 == 0 {
            MessageRole::Assistant
        } else {
            MessageRole::User
        };
        save(&s.db, child, n, role, &format!("tied {n}"), later).await;
    }
    save(
        &s.db,
        child,
        100,
        MessageRole::User,
        "unanswered",
        later + 1,
    )
    .await;
    save(&s.db, other, 101, MessageRole::User, "elsewhere", later).await;
    // The stored final answer is read, not the commentary saved with it.
    save(
        &s.db,
        child,
        102,
        MessageRole::Assistant,
        "working… done",
        later + 2,
    )
    .await;
    s.db.save_final_answer(&FinalAnswer {
        message_id: Uuid::from_u128(102),
        text: "done".into(),
    })
    .await
    .unwrap();

    let (pages, entries) = history(&woken, child).await;
    assert!(pages > 3, "{pages}");
    let mut messages: Vec<(String, String, String)> = Vec::new();
    for entry in &entries {
        let id = entry["message_id"].as_str().unwrap();
        let text = entry["text"].as_str().unwrap();
        match messages.last_mut() {
            Some(last) if last.0 == id => {
                assert_eq!(entry["offset"], last.2.len());
                last.2.push_str(text);
            }
            _ => messages.push((
                id.into(),
                entry["role"].as_str().unwrap().into(),
                text.into(),
            )),
        }
    }
    let saved = s.db.list_messages(child).await.unwrap();
    assert_eq!(messages.len(), saved.len());
    for (read, saved) in messages.iter().zip(&saved) {
        assert_eq!(read.0, saved.id.to_string());
        let role = match saved.role {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
        };
        assert_eq!(read.1, role);
        let expected = if saved.id == Uuid::from_u128(102) {
            "done"
        } else {
            &saved.body
        };
        assert_eq!(read.2, expected);
    }
    assert!(messages.iter().any(|m| m.2 == long));
    let entry = |text: &str| entries.iter().find(|e| e["text"] == text).unwrap();
    assert_eq!(entry("brief")["turn_status"], "completed");
    assert_eq!(entry("again")["turn_status"], "failed");
    assert_eq!(entry("half a rep")["final_answer"], false);
    assert_eq!(entry("unanswered")["turn_status"], Value::Null);
    assert_eq!(entry("done")["final_answer"], true);
    // The latest-answer read is unchanged.
    let (text, _) = call(&woken, "read_linked_chat", json!({"chat_id": child})).await;
    assert!(text.ends_with("Its last answer:\n\ndone"), "{text}");

    // A cursor serves only the chat and the text it was made for.
    let (text, _) = call(&woken, "read_chat_history", json!({"chat_id": child})).await;
    let page: Value = serde_json::from_str(&text).unwrap();
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let (text, _) = call(&woken, "start_chat", json!({"brief":"b","title":"Two"})).await;
    let second = id_in(&text);
    s.next_run().await.answer("two");
    for (chat, cursor) in [
        (second, json!(cursor)),
        (child, json!("nonsense")),
        (
            child,
            json!(cursor.replace(&child.simple().to_string(), &second.simple().to_string())),
        ),
        (child, json!(format!("{cursor}0"))),
        (child, json!(7)),
    ] {
        let (text, error) = call(
            &woken,
            "read_chat_history",
            json!({"chat_id": chat, "cursor": cursor}),
        )
        .await;
        assert!(error && text.contains("cursor"), "{text}");
        assert!(!text.contains("tied"), "{text}");
    }
    let (text, error) = call(&woken, "read_chat_history", json!({"chat_id": parent})).await;
    assert!(error && text.contains("That is this chat"), "{text}");
    woken.answer("ok");
}

#[tokio::test]
async fn every_page_of_an_unlinked_history_needs_its_own_approval() {
    let mut s = setup(true).await;
    let a = s.named("Chat A").await;
    let b = s.named("Chat B").await;
    for n in 1..=(HISTORY_PAGE_MESSAGES as u128 + 1) {
        let body = format!("private {n}");
        save(&s.db, a, n, MessageRole::User, &body, n as i64).await;
    }
    let run = s.turn(b, "go").await;
    let (card, reading) = s
        .request_card(&run, "read_chat_history", json!({"chat_id": "chat a"}))
        .await;
    assert_eq!(card.title, "Share another chat's message history?");
    let InteractionKind::Approval(shown) = &card.kind else {
        panic!("expected approval")
    };
    assert!(shown.fields[0].value.contains(&a.to_string()));
    assert!(shown.fields[1].value.contains(&b.to_string()));
    let explanation = shown.explanation.as_deref().unwrap();
    assert!(explanation.contains("what you wrote"), "{explanation}");
    s.respond(b, &card, true);
    let (text, error) = reading.await.unwrap();
    assert!(!error && text.contains("private 1"), "{text}");
    let page: Value = serde_json::from_str(&text).unwrap();
    let next = json!({"chat_id": a, "cursor": page["next_cursor"]});
    let (card, reading) = s
        .request_card(&run, "read_chat_history", next.clone())
        .await;
    s.respond(b, &card, false);
    let (text, error) = reading.await.unwrap();
    assert!(
        error && text.contains("declined") && !text.contains("private"),
        "{text}"
    );
    let (card, reading) = s.request_card(&run, "read_chat_history", next).await;
    s.respond(b, &card, true);
    let (text, error) = reading.await.unwrap();
    assert!(!error && text.contains("private 51"), "{text}");
    assert_eq!(s.db.link_of_child(a).await.unwrap(), None);
    // Archived while the card was open: nothing is shared.
    let (card, reading) = s
        .request_card(&run, "read_chat_history", json!({"chat_id": a}))
        .await;
    s.queue.set_archived(a, true).await.unwrap();
    s.respond(b, &card, true);
    let (text, error) = reading.await.unwrap();
    assert!(error && !text.contains("private"), "{text}");
    run.answer("ok");
}
