use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use smaller_talk_application::{
    ChatService, ConversationEvent, ConversationService, ExecutionAdapter, ExecutionError,
    ExecutionEvent, ExecutionRequest, PlanStore, SendMessageInput, SteerInput,
};
use smaller_talk_database::{
    SqliteChatStore, create_empty_database, migrate_existing, open_existing,
};
use smaller_talk_domain::{ChatPlan, ExecutionBinding, PlanChange, PlanStep, StepStatus};
use tokio::sync::mpsc;
use uuid::Uuid;

/// The steered message in the "steer" script, so the test can find it again.
const STEER_ID: Uuid = Uuid::from_u128(77);

/// Plays the events a provider sends for each prompt. Prompts starting with "fail" end in
/// an error; "start over" opens a new provider session.
struct Scripted;

fn step(text: &str, status: StepStatus) -> PlanStep {
    PlanStep {
        text: text.into(),
        active_form: None,
        status,
    }
}

fn create(call: &str, text: &str) -> PlanChange {
    PlanChange::Create {
        call: call.into(),
        step: PlanStep {
            text: text.into(),
            active_form: Some(format!("{text}ing")),
            status: StepStatus::Pending,
        },
    }
}

fn created(call: &str, id: &str) -> PlanChange {
    PlanChange::Created {
        call: call.into(),
        id: id.into(),
    }
}

fn update(id: &str, status: StepStatus) -> PlanChange {
    PlanChange::Update {
        id: id.into(),
        status: Some(status),
        text: None,
        active_form: None,
    }
}

fn script(prompt: &str) -> Vec<ExecutionEvent> {
    let plan = |changes: Vec<PlanChange>| changes.into_iter().map(ExecutionEvent::PlanChanged);
    let text = |t: &str| ExecutionEvent::TextDelta(t.into());
    match prompt {
        "plan it" => plan(vec![
            create("call-1", "Read code"),
            // This call never gets its result, so the step must not outlive the turn.
            create("call-2", "Lost step"),
            created("call-1", "1"),
            update("1", StepStatus::InProgress),
        ])
        .chain([text("Done.")])
        .collect(),
        "finish it" => plan(vec![update("1", StepStatus::Completed)])
            .chain([text("Done.")])
            .collect(),
        "start over" => plan(vec![PlanChange::Update {
            id: "1".into(),
            status: Some(StepStatus::InProgress),
            text: Some("Fresh start".into()),
            active_form: None,
        }])
        .chain([text("Done.")])
        .collect(),
        // Asks a question mid-turn, works on, and is steered at the end.
        "steer" => plan(vec![create("call-s", "Test"), created("call-s", "2")])
            .chain([
                text("Which suite?"),
                ExecutionEvent::QuestionAnswered("The unit suite".into()),
            ])
            .chain(plan(vec![update("2", StepStatus::InProgress)]))
            .chain([
                text("Running."),
                ExecutionEvent::InputAccepted(SteerInput {
                    skills: vec![],
                    id: STEER_ID,
                    prompt: "Also lint".into(),
                    attachments: vec![],
                }),
                text("Linting too."),
            ])
            .collect(),
        // An update for a task that doesn't exist, as Claude sends before the tool fails.
        "stray update" => plan(vec![update("99", StepStatus::InProgress)])
            .chain([text("No such task.")])
            .collect(),
        "fail midway" => plan(vec![create("call-f", "Half done")])
            .chain([text("Partial")])
            .collect(),
        "todo list" => plan(vec![PlanChange::Replace(vec![
            step("Outline", StepStatus::Completed),
            step("Draft", StepStatus::InProgress),
        ])])
        .chain([text("Listed.")])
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
        let session = if request.prompt == "start over" {
            Some("session-2")
        } else {
            request.binding.is_none().then_some("session-1")
        };
        if let Some(session) = session {
            let _ = events.send(ExecutionEvent::BindingEstablished(ExecutionBinding {
                instructions_fingerprint: None,
                adapter_key: "claude".into(),
                native_session_id: session.into(),
            }));
        }
        for event in script(&request.prompt) {
            let _ = events.send(event);
        }
        if request.prompt.starts_with("fail") {
            return Err(ExecutionError::new("Claude disconnected"));
        }
        Ok(())
    }
}

struct Turn {
    user: Uuid,
    /// Each shown list, in order.
    plans: Vec<ChatPlan>,
    events: Vec<ConversationEvent>,
}

impl Turn {
    fn last_plan(&self) -> ChatPlan {
        self.plans.last().cloned().unwrap_or_default()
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
    let (mut user, mut plans, mut events) = (None, Vec::new(), Vec::new());
    while let Some(event) = receiver.recv().await {
        match &event {
            ConversationEvent::UserMessage(message) if user.is_none() => user = Some(message.id),
            ConversationEvent::Plan { plan, .. } => plans.push(plan.clone()),
            _ => {}
        }
        events.push(event);
    }
    let result = task.await.expect("turn joins");
    assert_eq!(result.is_err(), prompt.starts_with("fail"), "{prompt}");
    Turn {
        user: user.expect("user message"),
        plans,
        events,
    }
}

fn shown(plan: &ChatPlan) -> Vec<(String, StepStatus)> {
    plan.steps()
        .into_iter()
        .map(|s| (s.text, s.status))
        .collect()
}

async fn setup() -> (
    tempfile::TempDir,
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
        .with_plans(store.clone()),
    );
    (directory, store, service, chat.id)
}

#[tokio::test]
async fn task_changes_show_live_persist_and_follow_the_provider_session() {
    let (_dir, store, service, chat) = setup().await;

    let first = send(&service, chat, "plan it").await;
    let live = first.last_plan();
    assert_eq!(shown(&live), [("Read code".into(), StepStatus::InProgress)]);
    assert_eq!(live.anchor, Some(first.user));
    assert_eq!(live.session.as_deref(), Some("session-1"));
    assert_eq!(
        store.plan(chat).await.unwrap(),
        live,
        "the last shown plan is saved"
    );

    // Task IDs from an earlier turn still apply, and the list moves to the newer turn.
    let second = send(&service, chat, "finish it").await;
    let live = second.last_plan();
    assert_eq!(shown(&live), [("Read code".into(), StepStatus::Completed)]);
    assert_eq!(live.anchor, Some(second.user));

    // A turn that leaves the list alone neither shows nor saves a change.
    let untouched = send(&service, chat, "just chat").await;
    assert!(untouched.plans.is_empty());
    assert_eq!(store.plan(chat).await.unwrap(), live);

    // Task 1 of a new provider session is a different task.
    let live = send(&service, chat, "start over").await.last_plan();
    assert_eq!(
        shown(&live),
        [("Fresh start".into(), StepStatus::InProgress)]
    );
    assert_eq!(live.session.as_deref(), Some("session-2"));
}

#[tokio::test]
async fn answers_and_steering_keep_the_list_at_the_end_of_its_turn() {
    let (_dir, store, service, chat) = setup().await;
    let turn = send(&service, chat, "steer").await;

    let answer = turn
        .events
        .iter()
        .find_map(|e| match e {
            ConversationEvent::UserAnswer(message) => Some(message.id),
            _ => None,
        })
        .expect("the answer is a message");
    let anchors: Vec<_> = turn.plans.iter().map(|p| p.anchor).collect();
    assert_eq!(
        anchors,
        [
            Some(turn.user), // Test created
            Some(turn.user), // ...and given its ID
            Some(answer),    // the answer ends the turn's first part
            Some(answer),    // Test starts after the answer
            Some(STEER_ID),  // the steer moves the list below it, with no new change
        ]
    );
    // Each move arrives after the message it follows, so the transcript can place it.
    let position =
        |pred: &dyn Fn(&ConversationEvent) -> bool| turn.events.iter().position(pred).unwrap();
    let steer_shown =
        position(&|e| matches!(e, ConversationEvent::UserMessage(m) if m.id == STEER_ID));
    let moved = position(
        &|e| matches!(e, ConversationEvent::Plan { plan, .. } if plan.anchor == Some(STEER_ID)),
    );
    assert!(steer_shown < moved);

    let saved = store.plan(chat).await.unwrap();
    assert_eq!(saved.anchor, Some(STEER_ID));
    assert_eq!(shown(&saved), [("Test".into(), StepStatus::InProgress)]);
}

#[tokio::test]
async fn stray_updates_failed_turns_and_whole_lists() {
    let (_dir, store, service, chat) = setup().await;

    // An unknown bare ID is not a step: nothing shows and nothing is saved.
    let stray = send(&service, chat, "stray update").await;
    assert!(stray.plans.is_empty());
    assert!(store.plan(chat).await.unwrap().is_empty());

    // A failed turn still drops the step that never got its ID, and saves that.
    let failed = send(&service, chat, "fail midway").await;
    assert_eq!(
        failed.plans.iter().map(shown).collect::<Vec<_>>(),
        [vec![("Half done".into(), StepStatus::Pending)], vec![]]
    );
    assert!(store.plan(chat).await.unwrap().is_empty());

    // A whole list (TodoWrite, or Codex's plan) replaces earlier tasks and moves turns.
    send(&service, chat, "plan it").await;
    let listed = send(&service, chat, "todo list").await;
    let live = listed.last_plan();
    assert_eq!(
        shown(&live),
        [
            ("Outline".into(), StepStatus::Completed),
            ("Draft".into(), StepStatus::InProgress),
        ]
    );
    assert_eq!(live.anchor, Some(listed.user));
    assert_eq!(live.active().unwrap().text, "Draft");
    assert_eq!(store.plan(chat).await.unwrap(), live);
}
