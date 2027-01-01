//! Which assistant messages count as finished replies, through the real turn event path.
mod sqlite;
#[allow(dead_code)]
mod support;

use smaller_talk_application::*;
use smaller_talk_database::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::Run;
use std::sync::Arc;
use tokio::sync::mpsc;
use uuid::Uuid;

struct Setup {
    _dir: tempfile::TempDir,
    store: Arc<SqliteChatStore>,
    service: Arc<ConversationService>,
    runs: mpsc::UnboundedReceiver<Run>,
    chat: Uuid,
}

async fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let store = sqlite::store(&dir.path().join("chats.sqlite3")).await;
    let chat = ChatService::new(store.clone(), store.clone())
        .create_empty_chat()
        .await
        .unwrap()
        .id;
    let (service, runs) = support::conversation(&store, dir.path());
    Setup {
        _dir: dir,
        store,
        service: Arc::new(service),
        runs,
        chat,
    }
}

/// Run one turn. `drive` plays the provider's side; failing means the provider errors out.
async fn run(s: &mut Setup, drive: impl FnOnce(&Events), fail: bool) -> Vec<ConversationEvent> {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let service = s.service.clone();
    let chat_id = s.chat;
    let task = tokio::spawn(async move {
        service
            .send_message(
                SendMessageInput {
                    chat_id,
                    prompt: "go".into(),
                },
                sender,
            )
            .await
    });
    let run = s.runs.recv().await.unwrap();
    let Run { events, finish, .. } = run;
    drive(&events);
    // Closing the stream is what ends the turn's event loop.
    drop(events);
    finish
        .send(if fail {
            Err("provider failed".into())
        } else {
            Ok(())
        })
        .unwrap();
    assert_eq!(task.await.unwrap().is_err(), fail);
    let mut events = Vec::new();
    while let Some(event) = receiver.recv().await {
        events.push(event);
    }
    events
}

type Events = mpsc::UnboundedSender<ExecutionEvent>;

fn delta(events: &Events, text: &str) {
    events.send(ExecutionEvent::TextDelta(text.into())).unwrap();
}

fn completed(events: &[ConversationEvent]) -> Vec<Uuid> {
    events
        .iter()
        .filter_map(|e| match e {
            ConversationEvent::ReplyCompleted { message_id, .. } => Some(*message_id),
            _ => None,
        })
        .collect()
}

fn assistant(events: &[ConversationEvent]) -> Vec<Message> {
    events
        .iter()
        .filter_map(|e| match e {
            ConversationEvent::AssistantMessage(m) => Some(m.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn streamed_and_snapshot_replies_become_complete_only_when_the_turn_succeeds() {
    let mut s = setup().await;
    let events = run(
        &mut s,
        |r| {
            delta(r, "Hello ");
            delta(r, "there");
        },
        false,
    )
    .await;
    let streamed = assistant(&events).pop().unwrap();
    assert_eq!(streamed.body, "Hello there");
    assert_eq!(completed(&events), vec![streamed.id]);
    let events = run(
        &mut s,
        |r| {
            for text in ["Draft", "Final snapshot"] {
                r.send(ExecutionEvent::TextSnapshot(text.into())).unwrap();
            }
        },
        false,
    )
    .await;
    let snapshot = assistant(&events).pop().unwrap();
    assert_eq!(snapshot.body, "Final snapshot");
    assert_eq!(completed(&events), vec![snapshot.id]);
    // The event follows the save, so a reload agrees.
    let saved = s.store.completed_replies(s.chat).await.unwrap();
    assert!(saved[&streamed.id].is_some());
    assert!(events.iter().any(|e| matches!(e, ConversationEvent::ReplyCompleted { completed_at_ms, .. } if Some(*completed_at_ms) == saved[&snapshot.id])));
}

#[tokio::test]
async fn failed_turns_leave_their_partial_reply_unreadable_even_after_reload() {
    let mut s = setup().await;
    let events = run(&mut s, |r| delta(r, "Half an ans"), true).await;
    let partial = assistant(&events)
        .pop()
        .expect("partial text is still saved");
    assert_eq!(partial.body, "Half an ans");
    assert!(completed(&events).is_empty());
    assert!(s.store.completed_replies(s.chat).await.unwrap().is_empty());
}

#[tokio::test]
async fn steering_commits_an_earlier_segment_but_only_the_last_message_is_complete() {
    let mut s = setup().await;
    let events = run(
        &mut s,
        |r| {
            delta(r, "Before the change");
            r.send(ExecutionEvent::InputAccepted(SteerInput {
                skills: Vec::new(),
                id: Uuid::new_v4(),
                prompt: "correction".into(),
                attachments: Vec::new(),
            }))
            .unwrap();
            delta(r, "After the change");
        },
        false,
    )
    .await;
    let messages = assistant(&events);
    let before = messages
        .iter()
        .find(|m| m.body == "Before the change")
        .unwrap();
    let after = messages
        .iter()
        .find(|m| m.body == "After the change")
        .unwrap();
    assert_eq!(completed(&events), vec![after.id]);
    let saved = s.store.completed_replies(s.chat).await.unwrap();
    assert!(saved.contains_key(&after.id) && !saved.contains_key(&before.id));
}

#[tokio::test]
async fn old_replies_are_known_only_through_a_saved_final_answer() {
    let s = setup().await;
    let (store, chat) = (&s.store, s.chat);
    let message = |body: &str| NewMessage {
        id: Uuid::new_v4(),
        chat_id: chat,
        role: MessageRole::Assistant,
        body: body.into(),
        created_at: chrono::Utc::now(),
    };
    let legacy = store
        .append_message(message("legacy, no evidence"))
        .await
        .unwrap();
    let answered = store
        .append_message(message("legacy with answer"))
        .await
        .unwrap();
    store
        .save_final_answer(&FinalAnswer {
            message_id: answered.id,
            text: answered.body.clone(),
        })
        .await
        .unwrap();
    let saved = store.completed_replies(chat).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[&answered.id], None);
    assert!(!saved.contains_key(&legacy.id));
}

#[tokio::test]
async fn usage_is_forwarded_for_the_executing_chat_and_provider() {
    let mut s = setup().await;
    let update = UsageUpdate::Context {
        used: 25,
        capacity: 100,
    };
    let events = run(
        &mut s,
        |tx| {
            tx.send(ExecutionEvent::Usage(update.clone())).unwrap();
            delta(tx, "Done");
        },
        false,
    )
    .await;
    assert!(events.contains(&ConversationEvent::Usage {
        chat_id: s.chat,
        provider: Provider::Codex,
        update,
    }));
}
