use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use smaller_talk_application::{
    ChatService, ConversationEvent, ConversationService, DelegationStore, ExecutionAdapter,
    ExecutionError, ExecutionEvent, ExecutionRequest, SendMessageInput, SteerInput,
};
use smaller_talk_database::{
    SqliteChatStore, create_empty_database, migrate_existing, open_existing,
};
use smaller_talk_domain::{
    ChatDelegations, DelegationChange, DelegationOutcome, DelegationStatus, DelegationUsage,
};
use tokio::sync::mpsc;
use uuid::Uuid;

/// The steered message in the "steer" script, so the test can find it again.
const STEER_ID: Uuid = Uuid::from_u128(88);

/// Plays the events a provider sends for each prompt. Prompts starting with "fail" end in
/// an error.
struct Scripted;

fn started(id: &str, label: &str) -> DelegationChange {
    DelegationChange::Started {
        id: id.into(),
        label: label.into(),
        model: Some("small".into()),
    }
}

fn finished(id: &str, report: &str) -> DelegationChange {
    DelegationChange::Finished {
        id: id.into(),
        outcome: DelegationOutcome::Completed,
        report: Some(report.into()),
        usage: DelegationUsage {
            tokens: Some(1200),
            tool_calls: Some(2),
            duration_ms: Some(3400),
        },
    }
}

fn script(prompt: &str) -> Vec<ExecutionEvent> {
    let runs =
        |changes: Vec<DelegationChange>| changes.into_iter().map(ExecutionEvent::DelegationChanged);
    let text = |t: &str| ExecutionEvent::TextDelta(t.into());
    match prompt {
        "delegate" => runs(vec![
            started("a", "Read the config"),
            DelegationChange::Progress {
                id: "a".into(),
                usage: DelegationUsage {
                    tokens: Some(300),
                    ..Default::default()
                },
            },
            DelegationChange::ModelResolved {
                id: "a".into(),
                model: "small-2".into(),
            },
            // Never started, so it must not outlive the turn.
            finished("ghost", "lost"),
        ])
        .chain([text("Started it.")])
        .chain(runs(vec![finished("a", "port = 8080")]))
        .chain([text(" It reported.")])
        .collect(),
        "delegate again" => runs(vec![
            started("b", "Check the tests"),
            finished("b", "All pass"),
        ])
        .chain([text("Done.")])
        .collect(),
        // One run before the user steers, one after; the first ends after the steer.
        "steer" => runs(vec![started("before", "Search the docs")])
            .chain([
                text("Searching."),
                ExecutionEvent::InputAccepted(SteerInput {
                    skills: vec![],
                    id: STEER_ID,
                    prompt: "Also the wiki".into(),
                    attachments: vec![],
                }),
            ])
            .chain(runs(vec![
                started("after", "Search the wiki"),
                finished("before", "Docs say yes"),
                finished("after", "Wiki says no"),
            ]))
            .chain([text("Both searched.")])
            .collect(),
        // The turn ends while its run still goes, as when a provider never reports its end.
        "abandon" => runs(vec![started("left", "Long job")])
            .chain([text("Leaving.")])
            .collect(),
        "fail midway" => runs(vec![started("broken", "Half done")])
            .chain([text("Partial")])
            .collect(),
        _ => vec![text("Done.")],
    }
}

#[async_trait]
impl ExecutionAdapter for Scripted {
    async fn execute(
        &self,
        request: ExecutionRequest,
        events: mpsc::UnboundedSender<ExecutionEvent>,
    ) -> Result<(), ExecutionError> {
        for event in script(&request.prompt) {
            let _ = events.send(event);
        }
        if request.prompt.starts_with("fail") {
            return Err(ExecutionError::new("Provider disconnected"));
        }
        Ok(())
    }
}

struct Turn {
    user: Uuid,
    /// Each shown set of runs, in order.
    shown: Vec<ChatDelegations>,
}

impl Turn {
    fn last(&self) -> ChatDelegations {
        self.shown.last().cloned().unwrap_or_default()
    }
}

async fn send(service: &Arc<ConversationService>, chat_id: Uuid, prompt: &str) -> Turn {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let task = {
        let service = service.clone();
        let prompt = prompt.to_owned();
        tokio::spawn(async move {
            service
                .send_message(SendMessageInput { chat_id, prompt }, sender)
                .await
        })
    };
    let (mut user, mut shown) = (None, Vec::new());
    while let Some(event) = receiver.recv().await {
        match event {
            ConversationEvent::UserMessage(message) if user.is_none() => user = Some(message.id),
            ConversationEvent::Delegations { delegations, .. } => shown.push(delegations),
            _ => {}
        }
    }
    let result = task.await.expect("turn joins");
    assert_eq!(result.is_err(), prompt.starts_with("fail"), "{prompt}");
    Turn {
        user: user.expect("user message"),
        shown,
    }
}

fn labels(runs: &ChatDelegations, anchor: Uuid) -> Vec<(String, DelegationStatus)> {
    runs.anchored_to(anchor)
        .map(|run| (run.label.clone(), run.status))
        .collect()
}

async fn setup() -> (
    tempfile::TempDir,
    PathBuf,
    Arc<SqliteChatStore>,
    Arc<ConversationService>,
    Uuid,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("chats.sqlite3");
    create_empty_database(&path).await.unwrap();
    migrate_existing(&path).await.unwrap();
    let store = Arc::new(SqliteChatStore::new(open_existing(&path).await.unwrap()));
    let chat = ChatService::new(store.clone(), store.clone())
        .create_empty_chat()
        .await
        .unwrap();
    let service = Arc::new(
        ConversationService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            Arc::new(Scripted),
            PathBuf::from("/tmp/smaller-talk-test-workspace"),
        )
        .with_delegations(store.clone()),
    );
    (directory, path, store, service, chat.id)
}

#[tokio::test]
async fn runs_show_live_under_their_turn_and_survive_reopening() {
    let (_dir, path, store, service, chat) = setup().await;

    let first = send(&service, chat, "delegate").await;
    let live = first.last();
    let run = live.get("a").expect("the run shows");
    assert_eq!(run.anchor, first.user);
    assert_eq!(run.status, DelegationStatus::Completed);
    assert_eq!(run.model.as_deref(), Some("small-2"));
    assert_eq!(run.report.as_deref(), Some("port = 8080"));
    assert_eq!(run.usage.tokens, Some(1200));
    assert!(live.get("ghost").is_none(), "a run that never started");
    // Shown as it started, as it changed, and as it reported; the unstarted change is not.
    assert_eq!(first.shown.len(), 4);
    assert_eq!(
        first.shown[0].get("a").unwrap().status,
        DelegationStatus::Running
    );

    // Each turn keeps its own runs.
    let second = send(&service, chat, "delegate again").await;
    let live = second.last();
    assert_eq!(
        labels(&live, first.user),
        [("Read the config".into(), DelegationStatus::Completed)]
    );
    assert_eq!(
        labels(&live, second.user),
        [("Check the tests".into(), DelegationStatus::Completed)]
    );
    assert_eq!(store.delegations(chat).await.unwrap(), live);

    // A turn without runs neither shows nor saves a change.
    let quiet = send(&service, chat, "just chat").await;
    assert!(quiet.shown.is_empty());

    // Reopening the app reads the same runs back.
    drop(service);
    drop(store);
    let reopened = SqliteChatStore::new(open_existing(&path).await.unwrap());
    let restored = reopened.delegations(chat).await.unwrap();
    assert_eq!(restored.runs(), live.runs());
}

#[tokio::test]
async fn a_run_stays_with_the_message_current_when_it_started() {
    let (_dir, _path, store, service, chat) = setup().await;
    let turn = send(&service, chat, "steer").await;
    let saved = store.delegations(chat).await.unwrap();
    assert_eq!(
        labels(&saved, turn.user),
        [("Search the docs".into(), DelegationStatus::Completed)],
        "a run started before the steer stays above it, even though it ended after"
    );
    assert_eq!(
        labels(&saved, STEER_ID),
        [("Search the wiki".into(), DelegationStatus::Completed)]
    );
    assert_eq!(saved, turn.last());
}

#[tokio::test]
async fn no_run_outlives_its_turn() {
    let (_dir, _path, store, service, chat) = setup().await;

    let abandoned = send(&service, chat, "abandon").await;
    let live = abandoned.last();
    assert_eq!(
        labels(&live, abandoned.user),
        [("Long job".into(), DelegationStatus::Stopped)]
    );
    assert_eq!(store.delegations(chat).await.unwrap(), live);

    let failed = send(&service, chat, "fail midway").await;
    assert_eq!(
        failed
            .shown
            .iter()
            .map(|runs| labels(runs, failed.user))
            .collect::<Vec<_>>(),
        [
            vec![("Half done".into(), DelegationStatus::Running)],
            vec![("Half done".into(), DelegationStatus::Stopped)],
        ]
    );
    assert_eq!(store.delegations(chat).await.unwrap(), failed.last());

    // A run saved as running by a turn the app never finished (it quit) stops when the
    // next turn starts.
    let mut crashed = store.delegations(chat).await.unwrap();
    let anchor = failed.user;
    crashed.apply(
        anchor,
        DelegationChange::Started {
            id: "orphan".into(),
            label: "Orphan".into(),
            model: None,
        },
    );
    store.save_delegations(chat, &crashed).await.unwrap();
    let next = send(&service, chat, "just chat").await;
    assert_eq!(
        next.last().get("orphan").unwrap().status,
        DelegationStatus::Stopped
    );
    assert_eq!(
        store
            .delegations(chat)
            .await
            .unwrap()
            .get("orphan")
            .unwrap()
            .status,
        DelegationStatus::Stopped
    );
}
