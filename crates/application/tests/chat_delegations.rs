mod sqlite;
mod turns;
use smaller_talk_application::*;
use smaller_talk_database::{SqliteChatStore, open_existing};
use smaller_talk_domain::{
    ChatDelegations, DelegationChange, DelegationOutcome, DelegationStatus, DelegationUsage,
};
use turns::{Turn, send, setup};
use uuid::Uuid;

/// The steered message in the "steer" script, so the test can find it again.
const STEER_ID: Uuid = Uuid::from_u128(88);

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

fn script(request: &ExecutionRequest) -> Vec<ExecutionEvent> {
    let runs =
        |changes: Vec<DelegationChange>| changes.into_iter().map(ExecutionEvent::DelegationChanged);
    let text = |t: &str| ExecutionEvent::TextDelta(t.into());
    match request.prompt.as_str() {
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

impl Turn {
    fn shown(&self) -> impl DoubleEndedIterator<Item = &ChatDelegations> {
        self.events.iter().filter_map(|event| match event {
            ConversationEvent::Delegations { delegations, .. } => Some(delegations),
            _ => None,
        })
    }
    fn last(&self) -> ChatDelegations {
        self.shown().next_back().unwrap().clone()
    }
}

fn labels(runs: &ChatDelegations, anchor: Uuid) -> Vec<(String, DelegationStatus)> {
    runs.anchored_to(anchor)
        .map(|run| (run.label.clone(), run.status))
        .collect()
}

#[tokio::test]
async fn runs_show_live_under_their_turn_and_survive_reopening() {
    let (dir, store, service, chat) = setup(script).await;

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
    assert_eq!(first.shown().count(), 4);
    assert_eq!(
        first.shown().next().unwrap().get("a").unwrap().status,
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
    assert!(quiet.shown().next().is_none());

    // Reopening the app reads the same runs back.
    drop(service);
    drop(store);
    let reopened = SqliteChatStore::new(
        open_existing(&dir.path().join("chats.sqlite3"))
            .await
            .unwrap(),
    );
    let restored = reopened.delegations(chat).await.unwrap();
    assert_eq!(restored.runs(), live.runs());
}

#[tokio::test]
async fn a_run_stays_with_the_message_current_when_it_started() {
    let (_dir, store, service, chat) = setup(script).await;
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
    let (_dir, store, service, chat) = setup(script).await;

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
            .shown()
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
