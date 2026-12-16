mod sqlite;
mod turns;
use smaller_talk_application::*;
use smaller_talk_domain::{ChatPlan, ExecutionBinding, PlanChange, PlanStep, StepStatus};
use turns::{Turn, send, setup};
use uuid::Uuid;

/// The steered message in the "steer" script, so the test can find it again.
const STEER_ID: Uuid = Uuid::from_u128(77);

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

fn script(request: &ExecutionRequest) -> Vec<ExecutionEvent> {
    let mut events = changes(&request.prompt);
    let session = if request.prompt == "start over" {
        Some("session-2")
    } else {
        request.binding.is_none().then_some("session-1")
    };
    if let Some(session) = session {
        events.insert(
            0,
            ExecutionEvent::BindingEstablished(ExecutionBinding {
                instructions_fingerprint: None,
                adapter_key: "claude".into(),
                native_session_id: session.into(),
            }),
        );
    }
    events
}

fn changes(prompt: &str) -> Vec<ExecutionEvent> {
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

impl Turn {
    fn plans(&self) -> impl DoubleEndedIterator<Item = &ChatPlan> {
        self.events.iter().filter_map(|event| match event {
            ConversationEvent::Plan { plan, .. } => Some(plan),
            _ => None,
        })
    }
    fn last_plan(&self) -> ChatPlan {
        self.plans().next_back().unwrap().clone()
    }
}

fn shown(plan: &ChatPlan) -> Vec<(String, StepStatus)> {
    plan.steps()
        .into_iter()
        .map(|s| (s.text, s.status))
        .collect()
}

#[tokio::test]
async fn task_changes_show_live_persist_and_follow_the_provider_session() {
    let (_dir, store, service, chat) = setup(script).await;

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
    assert!(untouched.plans().next().is_none());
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
    let (_dir, store, service, chat) = setup(script).await;
    let turn = send(&service, chat, "steer").await;

    let answer = turn
        .events
        .iter()
        .find_map(|e| match e {
            ConversationEvent::UserAnswer(message) => Some(message.id),
            _ => None,
        })
        .expect("the answer is a message");
    let anchors: Vec<_> = turn.plans().map(|p| p.anchor).collect();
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
    let (_dir, store, service, chat) = setup(script).await;

    // An unknown bare ID is not a step: nothing shows and nothing is saved.
    let stray = send(&service, chat, "stray update").await;
    assert!(stray.plans().next().is_none());
    assert!(store.plan(chat).await.unwrap().is_empty());

    // A failed turn still drops the step that never got its ID, and saves that.
    let failed = send(&service, chat, "fail midway").await;
    assert_eq!(
        failed.plans().map(shown).collect::<Vec<_>>(),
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
