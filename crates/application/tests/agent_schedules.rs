//! Schedules made from a chat (#49): a scripted agent calls the real tool server over HTTP,
//! the approval card arrives in its turn's events, and the answer goes back through the queue.
mod support;
pub mod tools;
use serde_json::{Value, json};
use smaller_talk_application::*;
use smaller_talk_domain::*;
use smaller_talk_infrastructure::testing::Run;
use tools::{Setup, call_at as call, instructions, setup, tool_names};
use uuid::Uuid;

fn settings(mode: PermissionMode, plan_mode: bool) -> ExecutionSettings {
    ExecutionSettings {
        provider: Provider::Codex,
        model: Some("test-model".into()),
        effort: Some("high".into()),
        plan_mode,
        permissions: [(Provider::Codex, mode)].into(),
    }
}

const SCHEDULE_TOOLS: [&str; 6] = [
    "list_schedules",
    "create_schedule",
    "update_schedule",
    "set_schedule_enabled",
    "delete_schedule",
    "run_schedule_now",
];

impl Setup {
    async fn chat(&self, mode: PermissionMode, plan_mode: bool) -> Uuid {
        self.chats
            .create_chat_with_defaults(Some(settings(mode, plan_mode)))
            .await
            .unwrap()
            .id
    }

    /// Start a turn in `chat` and return it, still running, to call tools from.
    async fn turn(&mut self, chat: Uuid) -> Run {
        self.send(chat, "Please schedule it.").await;
        self.next_run().await
    }

    /// The next approval card shown in `chat`.
    async fn card(&mut self, chat: Uuid) -> Interaction {
        loop {
            let event = self.next_event("a card should be shown").await;
            if let QueueEvent::Conversation(ConversationEvent::Interaction {
                chat_id,
                interaction,
            }) = event
                && chat_id == chat
            {
                return interaction;
            }
        }
    }

    /// Wait for the card to be taken down after it was answered.
    async fn resolved(&mut self, chat: Uuid, id: &str) {
        loop {
            let event = self.next_event("the card should be resolved").await;
            if let QueueEvent::Conversation(ConversationEvent::InteractionResolved {
                chat_id,
                id: resolved,
            }) = event
                && chat_id == chat
                && resolved == id
            {
                return;
            }
        }
    }

    fn respond(&self, chat: Uuid, interaction: &Interaction, approved: bool) {
        self.queue.respond(RespondQueueInput {
            chat_id: chat,
            response: InteractionResponse {
                id: interaction.id.clone(),
                approved,
                answers: Default::default(),
                elicitation: None,
            },
        });
    }

    async fn schedules(&self) -> Vec<Schedule> {
        self.scheduler
            .summaries()
            .await
            .unwrap()
            .into_iter()
            .map(|summary| summary.schedule)
            .collect()
    }

    /// Ask, show the card, answer it, and return the card and the tool's reply.
    async fn asked(
        &mut self,
        run: &Run,
        tool: &'static str,
        arguments: Value,
        approve: bool,
    ) -> (Interaction, String, bool) {
        let endpoint = run.request.linked_chats.clone().expect("tools offered");
        let call = tokio::spawn(async move { call(&endpoint, tool, arguments).await });
        let card = self.card(run.chat()).await;
        self.respond(run.chat(), &card, approve);
        self.resolved(run.chat(), &card.id).await;
        let (text, error) = call.await.unwrap();
        assert!(run.responses.is_empty(), "the answer reached the provider");
        (card, text, error)
    }
}

fn field<'a>(card: &'a Interaction, label: &str) -> &'a str {
    let InteractionKind::Approval(presentation) = &card.kind else {
        panic!("not an approval");
    };
    presentation
        .fields
        .iter()
        .find(|field| field.label == label)
        .map(|field| field.value.as_str())
        .unwrap_or_else(|| panic!("no {label} field in {presentation:?}"))
}

fn weekdays() -> Value {
    json!({
        "title": "Morning summary",
        "prompt": "Summarise yesterday's commits.",
        "repeat": { "kind": "weekdays", "time": "08:30" }
    })
}

#[tokio::test]
async fn the_tools_follow_the_scheduled_tasks_setting_alone() {
    let mut off = setup(false, false).await;
    let chat = off.chat(PermissionMode::FullAccess, false).await;
    let run = off.turn(chat).await;
    assert_eq!(run.request.linked_chats, None, "no server with both off");
    run.answer("Done.");

    let mut scheduled = setup(true, false).await;
    let chat = scheduled.chat(PermissionMode::FullAccess, false).await;
    let run = scheduled.turn(chat).await;
    assert_eq!(tool_names(&run).await, SCHEDULE_TOOLS);
    run.answer("Done.");

    let mut linked = setup(false, true).await;
    let chat = linked.chat(PermissionMode::FullAccess, false).await;
    let run = linked.turn(chat).await;
    let names = tool_names(&run).await;
    assert!(names.contains(&"start_chat".to_owned()));
    assert!(
        !names.iter().any(|name| name.contains("schedule")),
        "{names:?}"
    );
    run.answer("Done.");
}

#[tokio::test]
async fn creating_a_schedule_asks_even_in_full_access() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    let (card, text, error) = setup.asked(&run, "create_schedule", weekdays(), true).await;
    assert_eq!(card.title, "Create a schedule?");
    assert_eq!(field(&card, "Repeat"), "Weekdays at 08:30");
    assert_eq!(field(&card, "Prompt"), "Summarise yesterday's commits.");
    assert_eq!(field(&card, "Model"), "Codex, Test, high effort");
    assert_eq!(field(&card, "Permissions"), "Full access");
    assert!(!error, "{text}");
    assert!(
        text.contains("Created schedule \"Morning summary\""),
        "{text}"
    );
    let [schedule] = setup.schedules().await.try_into().unwrap();
    assert_eq!(
        schedule.cadence,
        Cadence::Weekdays {
            hour: 8,
            minute: 30
        }
    );
    assert!(schedule.enabled);
    assert!(schedule.next_due_at.is_some());
    assert_eq!(schedule.project_id, None);
    assert_eq!(
        schedule.execution,
        settings(PermissionMode::FullAccess, false)
    );
    assert_eq!(schedule.keep_runs, DEFAULT_KEEP_RUNS);
    run.answer("Done.");
}

#[tokio::test]
async fn a_declined_change_changes_nothing() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::Supervised, false).await;
    let run = setup.turn(chat).await;
    let (card, text, error) = setup
        .asked(&run, "create_schedule", weekdays(), false)
        .await;
    let InteractionKind::Approval(presentation) = &card.kind else {
        panic!("not an approval");
    };
    assert!(
        presentation
            .explanation
            .as_deref()
            .unwrap()
            .contains("waits, unseen"),
        "Supervised runs can stall"
    );
    assert!(error);
    assert!(text.contains("declined"), "{text}");
    assert!(setup.schedules().await.is_empty());
    run.answer("Done.");
}

#[tokio::test]
async fn the_agent_can_list_change_turn_off_run_and_delete() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    setup.asked(&run, "create_schedule", weekdays(), true).await;
    let id = setup.schedules().await[0].id;
    let endpoint = run.request.linked_chats.clone().unwrap();

    let (text, error) = call(&endpoint, "list_schedules", json!({})).await;
    assert!(!error, "{text}");
    let listed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed[0]["schedule_id"], id.to_string());
    assert_eq!(
        listed[0]["repeat"],
        json!({"kind":"weekdays","time":"08:30"})
    );
    assert_eq!(listed[0]["prompt"], "Summarise yesterday's commits.");

    let (card, text, error) = setup
        .asked(
            &run,
            "update_schedule",
            json!({
                "schedule_id": id,
                "repeat": { "kind": "weekly", "day": "friday", "time": "17:00" },
                "model": "other-model"
            }),
            true,
        )
        .await;
    assert!(!error, "{text}");
    assert_eq!(
        field(&card, "Repeat"),
        "Weekdays at 08:30 → Fridays at 17:00"
    );
    assert_eq!(
        field(&card, "Model"),
        "Codex, Test, high effort → Codex, Other, medium effort"
    );
    let schedule = setup.scheduler.find(id).await.unwrap().unwrap();
    assert_eq!(schedule.execution.model.as_deref(), Some("other-model"));
    assert_eq!(schedule.title, "Morning summary", "kept");

    let (_, text, error) = setup
        .asked(
            &run,
            "set_schedule_enabled",
            json!({"schedule_id": id, "enabled": false}),
            true,
        )
        .await;
    assert!(!error, "{text}");
    assert!(!setup.scheduler.find(id).await.unwrap().unwrap().enabled);

    let (_, text, error) = setup
        .asked(&run, "delete_schedule", json!({"schedule_id": id}), true)
        .await;
    assert!(!error, "{text}");
    assert!(setup.schedules().await.is_empty());
    run.answer("Done.");
}

#[tokio::test]
async fn run_now_starts_a_run_whose_chat_may_only_look() {
    let mut setup = setup(true, false).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    setup.asked(&run, "create_schedule", weekdays(), true).await;
    let id = setup.schedules().await[0].id;
    let (_, text, error) = setup
        .asked(&run, "run_schedule_now", json!({"schedule_id": id}), true)
        .await;
    assert!(!error, "{text}");
    assert_eq!(instructions(&run).await, None, "linked chats are off");
    run.answer("Done.");
    let scheduled = setup.next_run().await;
    assert_eq!(scheduled.request.prompt, "Summarise yesterday's commits.");
    assert_eq!(tool_names(&scheduled).await, ["list_schedules"]);
    // Schedules need no instructions, and a scheduled run starts no chats.
    assert_eq!(instructions(&scheduled).await, None);
    let endpoint = scheduled.request.linked_chats.clone().unwrap();
    let (text, error) = call(&endpoint, "delete_schedule", json!({"schedule_id": id})).await;
    assert!(error);
    assert!(text.contains("started by a schedule"), "{text}");
    assert_eq!(setup.schedules().await.len(), 1);
    scheduled.answer("Done.");
}

#[tokio::test]
async fn bad_requests_and_plan_mode_are_refused_without_a_card() {
    let mut setup = setup(true, false).await;
    let planning = setup.chat(PermissionMode::FullAccess, true).await;
    let run = setup.turn(planning).await;
    let endpoint = run.request.linked_chats.clone().unwrap();
    let (text, error) = call(&endpoint, "create_schedule", weekdays()).await;
    assert!(error);
    assert!(text.contains("Plan mode"), "{text}");
    run.answer("Done.");

    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    let endpoint = run.request.linked_chats.clone().unwrap();
    for (arguments, expected) in [
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"daily","time":"25:00"}}),
            "between 00:00 and 23:59",
        ),
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"hourly"}}),
            "Unknown repeat kind",
        ),
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"weekly","time":"09:00"}}),
            "day is required",
        ),
        (
            json!({"title":"T","prompt":"  ","repeat":{"kind":"daily","time":"09:00"}}),
            "Write the prompt",
        ),
        (
            json!({"title":"T","prompt":"P","repeat":{"kind":"daily","time":"09:00"},"model":"nope"}),
            "not available",
        ),
    ] {
        let (text, error) = call(&endpoint, "create_schedule", arguments).await;
        assert!(error, "{text}");
        assert!(text.contains(expected), "{text}");
    }
    let (text, error) = call(
        &endpoint,
        "delete_schedule",
        json!({"schedule_id": Uuid::new_v4()}),
    )
    .await;
    assert!(error);
    assert!(text.contains("list_schedules"), "{text}");
    assert!(setup.schedules().await.is_empty());
    assert!(
        setup
            .watched
            .events
            .try_recv()
            .into_iter()
            .all(|event| !matches!(
                event,
                QueueEvent::Conversation(ConversationEvent::Interaction { .. })
            )),
        "no card for a refused call"
    );
    run.answer("Done.");
}

#[tokio::test]
async fn a_scheduled_run_is_not_told_about_start_chat_even_with_linked_chats_on() {
    let mut setup = setup(true, true).await;
    let chat = setup.chat(PermissionMode::FullAccess, false).await;
    let run = setup.turn(chat).await;
    assert!(
        instructions(&run)
            .await
            .is_some_and(|t| t.contains("start_chat"))
    );
    setup.asked(&run, "create_schedule", weekdays(), true).await;
    let id = setup.schedules().await[0].id;
    setup
        .asked(&run, "run_schedule_now", json!({"schedule_id": id}), true)
        .await;
    run.answer("Done.");
    let scheduled = setup.next_run().await;
    assert_eq!(instructions(&scheduled).await, None);
    scheduled.answer("Done.");
}
