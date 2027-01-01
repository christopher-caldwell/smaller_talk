//! Linked chats in the window: the sidebar, the "Started by" line, notes and the approval.
use super::*;
use crate::shell::run_blocks::tests::{Harness, click, wait};
use gpui::{TestAppContext, VisualTestContext};
use smaller_talk_domain::{QuestionReply, chat_answer};

/// A chat linked to the harness chat, stored before the window opens.
fn linked_child(harness: &Harness) -> Uuid {
    let child = harness
        .runtime
        .block_on(harness.services.chats.create_empty_chat())
        .unwrap()
        .id;
    harness.runtime.block_on(async {
        sqlx::query(
            "INSERT INTO chat_links (child_chat_id, parent_chat_id, created_at) VALUES (?, ?, 0)",
        )
        .bind(child.to_string())
        .bind(harness.chat.to_string())
        .execute(harness.store.pool())
        .await
        .unwrap();
    });
    child
}

fn top(selector: String, cx: &mut VisualTestContext) -> gpui::Pixels {
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
        .expect("drawn")
        .origin
        .y
}

#[gpui::test]
fn a_child_is_listed_under_its_parent_and_the_parent_says_it_waits(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let child = linked_child(&harness);
    let parent = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    // The links are read at startup.
    wait(&view, cx, |v| v.parents.get(&child) == Some(&parent));
    cx.run_until_parked();
    // The child is newer, so without nesting it would be listed first.
    assert!(top(format!("chat-row-{child}"), cx) > top(format!("chat-row-{parent}"), cx));
    assert!(
        cx.debug_bounds(Box::leak(format!("nested-{child}").into_boxed_str()))
            .is_some()
    );
    assert!(
        cx.debug_bounds(Box::leak(format!("nested-{parent}").into_boxed_str()))
            .is_none()
    );

    view.update(cx, |v, cx| {
        v.background.insert(
            child,
            BackgroundTurn {
                activity: Some(Activity::Waiting),
                pending: None,
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("children-1 waiting for you").is_some());

    // A deleted parent leaves an ordinary chat.
    view.update(cx, |v, cx| {
        v.apply_event(UiEvent::Deleted(parent), cx);
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(Box::leak(format!("nested-{child}").into_boxed_str()))
            .is_none()
    );
}

#[gpui::test]
fn a_child_shows_who_started_it_and_opens_it(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let child = linked_child(&harness);
    let parent = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    wait(&view, cx, |v| v.parents.contains_key(&child));
    assert!(
        cx.debug_bounds("started-by").is_none(),
        "the parent has no parent"
    );
    view.update(cx, |v, cx| v.open_chat(child, None, cx));
    wait(&view, cx, |v| {
        v.states.get(&child).is_some_and(|s| s.loaded)
    });
    click("started-by", cx);
    assert_eq!(view.read_with(cx, |v, _| v.active()), Some(parent));
}

#[gpui::test]
fn a_background_follow_up_in_any_chat_is_a_quiet_marker(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let marker = Uuid::new_v4();
    let store = harness.store.clone();
    let runtime = harness.runtime.handle().clone();
    let (view, cx) = harness.open("Answer", cx);
    // As in the app: the chat is open when the entry is queued and its origin saved.
    runtime
        .block_on(store.record_origin(&MessageOrigin {
            message_id: marker,
            chat_id: chat,
            origin_chat_id: chat,
            kind: OriginKind::BackgroundFollowUp,
        }))
        .unwrap();
    let message = Message {
        id: marker,
        chat_id: chat,
        role: MessageRole::User,
        body: BACKGROUND_FOLLOW_UP_TEXT.into(),
        created_at: chrono::Utc::now(),
    };
    view.update(cx, |v, cx| {
        v.apply_event(
            UiEvent::Queue(QueueEvent::Conversation(ConversationEvent::UserMessage(
                message,
            ))),
            cx,
        );
    });
    wait(&view, cx, |v| v.origins.contains_key(&marker));
    cx.run_until_parked();
    assert!(cx.debug_bounds("background-follow-up").is_some());
    assert!(cx.debug_bounds("linked-note").is_none());
}

#[gpui::test]
fn an_answer_in_a_chat_with_no_links_is_a_card(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let answer = Uuid::new_v4();
    let store = harness.store.clone();
    let runtime = harness.runtime.handle().clone();
    let (view, cx) = harness.open("Answer", cx);
    // Saved while the chat is open, as in the app.
    let asked = Uuid::new_v4();
    runtime
        .block_on(store.record_origin(&MessageOrigin {
            message_id: answer,
            chat_id: chat,
            origin_chat_id: asked,
            kind: OriginKind::Note,
        }))
        .unwrap();
    let message = Message {
        id: answer,
        chat_id: chat,
        role: MessageRole::User,
        body: chat_answer("Chat A", asked, QuestionReply::Answer("One file.")),
        created_at: chrono::Utc::now(),
    };
    view.update(cx, |v, cx| {
        v.apply_event(
            UiEvent::Queue(QueueEvent::Conversation(ConversationEvent::UserMessage(
                message,
            ))),
            cx,
        );
    });
    wait(&view, cx, |v| v.origins.contains_key(&answer));
    cx.run_until_parked();
    assert!(cx.debug_bounds("linked-note").is_some());
    // The answer is folded behind its toggle, since the agent repeats it.
    assert!(cx.debug_bounds("answer-toggle").is_some());
}

#[gpui::test]
fn an_undelivered_reply_stays_visible_in_the_asked_chat(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let question = Uuid::new_v4();
    let reply = Uuid::new_v4();
    harness
        .runtime
        .block_on(harness.store.record_origin(&MessageOrigin {
            message_id: question,
            chat_id: chat,
            origin_chat_id: Uuid::new_v4(),
            kind: OriginKind::Question,
        }))
        .unwrap();
    let (view, cx) = harness.open("Answer", cx);
    let message = |id, role, body: &str| Message {
        id,
        chat_id: chat,
        role,
        body: body.into(),
        created_at: chrono::Utc::now(),
    };
    view.update(cx, |v, cx| {
        for event in [
            ConversationEvent::UserMessage(message(question, MessageRole::User, "Why?")),
            ConversationEvent::AssistantMessage(message(reply, MessageRole::Assistant, "Because.")),
        ] {
            v.apply_event(UiEvent::Queue(QueueEvent::Conversation(event)), cx);
        }
    });
    wait(&view, cx, |v| v.origins.contains_key(&question));
    cx.run_until_parked();
    assert!(cx.debug_bounds("linked-note").is_some());
    assert!(
        cx.debug_bounds(Box::leak(format!("assistant-{reply}").into_boxed_str()))
            .is_some()
    );
}

#[gpui::test]
fn a_note_is_a_card_with_only_what_the_other_agent_wrote(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let child = linked_child(&harness);
    let parent = harness.chat;
    let note = Uuid::new_v4();
    harness
        .runtime
        .block_on(harness.store.record_origin(&MessageOrigin {
            message_id: note,
            chat_id: parent,
            origin_chat_id: child,
            kind: OriginKind::Note,
        }))
        .unwrap();
    let (view, cx) = harness.open("Answer", cx);
    wait(&view, cx, |v| v.parents.contains_key(&child));
    let message = Message {
        id: note,
        chat_id: parent,
        role: MessageRole::User,
        body: linked_chat_note("Kid", child, TurnOutcome::Completed, "**Done.**"),
        created_at: chrono::Utc::now(),
    };
    view.update(cx, |v, cx| {
        v.apply_event(
            UiEvent::Queue(QueueEvent::Conversation(ConversationEvent::UserMessage(
                message.clone(),
            ))),
            cx,
        );
    });
    wait(&view, cx, |v| v.origins.contains_key(&note));
    cx.run_until_parked();
    assert!(cx.debug_bounds("linked-note").is_some());
    assert!(cx.debug_bounds("message-instructions").is_none());
    let shown = view.read_with(cx, |v, _| v.displayed_response(&message));
    assert_eq!(shown, ("**Done.**".into(), None));
    // The stored text, header and all, is unchanged.
    let stored = view.read_with(cx, |v, _| {
        v.states[&parent]
            .messages
            .iter()
            .find(|m| m.id == note)
            .map(|m| m.body.clone())
    });
    assert_eq!(stored, Some(message.body.clone()));
    click("note-chat-0", cx);
    assert_eq!(view.read_with(cx, |v, _| v.active()), Some(child));
}

#[gpui::test]
fn starting_a_chat_has_its_own_card(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let interaction = Interaction {
        id: "1".into(),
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
                provider_label: Some("Codex".into()),
                model_label: Some("GPT-6.2-Sol".into()),
                ..Default::default()
            })),
        }),
        deferred: false,
    };
    view.update(cx, |v, cx| {
        v.apply_conversation(
            ConversationEvent::Interaction {
                chat_id: chat,
                interaction,
            },
            cx,
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("start-chat").is_some());
    assert!(cx.debug_bounds("start-chat-summary").is_some());
    assert!(
        cx.debug_bounds("approve-request").is_none(),
        "not the generic card"
    );
    assert!(
        cx.debug_bounds("start-chat-tool").is_none(),
        "the tool is a detail"
    );
    click("approval-details", cx);
    assert!(cx.debug_bounds("start-chat-tool").is_some());
}

#[gpui::test]
fn ask_cards_survive_background_turns_messages_and_provider_prompts(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = linked_child(&harness);
    let (view, cx) = harness.open("Answer", cx);
    let first = "smaller-talk-approval-first";
    let second = "smaller-talk-approval-second";
    let card = |id: &str, action| ConversationEvent::Interaction {
        chat_id: chat,
        interaction: Interaction {
            id: id.into(),
            title: "Approve?".into(),
            deferred: action == ApprovalAction::AskChat,
            kind: InteractionKind::Approval(ApprovalPresentation {
                action,
                fields: vec![],
                explanation: None,
                raw_arguments: "{}".into(),
                allow_label: "Approve".into(),
                linked_chat: None,
            }),
        },
    };
    view.update(cx, |v, cx| {
        assert!(!v.states.contains_key(&chat));
        v.apply_event(UiEvent::Queue(QueueEvent::Started(chat)), cx);
        for id in [first, second] {
            v.apply_conversation(card(id, ApprovalAction::AskChat), cx);
        }
        v.apply_event(UiEvent::Queue(QueueEvent::Finished(chat, Ok(()))), cx);
        assert_eq!(v.chat_activity(chat), Some(Activity::Waiting));
        v.open_chat(chat, None, cx);
    });
    wait(&view, cx, |v| v.states[&chat].loaded);
    view.update(cx, |v, cx| {
        v.apply_conversation(
            ConversationEvent::UserMessage(Message {
                id: Uuid::new_v4(),
                chat_id: chat,
                role: MessageRole::User,
                body: "Another message".into(),
                created_at: chrono::Utc::now(),
            }),
            cx,
        );
        v.apply_conversation(card("provider", ApprovalAction::Tool), cx);
        v.respond(chat, false, cx);
        assert_eq!(v.offers[&chat].len(), 2);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("ask-chat-question").is_some());
    click("approval-details", cx);
    assert!(view.read_with(cx, |v, _| v.offers[&chat][0].details));
    click("approve-request", cx);
    view.update(cx, |v, _| {
        v.answer_offer(chat, first, true);
        assert_eq!(v.visible_request(chat).unwrap().request.id, second);
        v.answer_offer(chat, second, false);
        assert!(v.visible_request(chat).is_none());
    });
}

#[gpui::test]
fn an_unopened_chat_does_not_cache_answer_text(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat_id = linked_child(&harness);
    let (view, cx) = harness.open("Answer", cx);
    view.update(cx, |v, cx| {
        let answer = FinalAnswer {
            message_id: Uuid::new_v4(),
            text: "Background answer".into(),
        };
        v.apply_conversation(ConversationEvent::FinalAnswer { chat_id, answer }, cx);
        assert!(v.rewriting.sources.is_empty());
    });
}

#[gpui::test]
fn closing_a_tab_discards_its_pending_load(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = linked_child(&harness);
    let (view, cx) = harness.open("Answer", cx);
    view.update(cx, |v, cx| {
        let target = Uuid::new_v4();
        v.open_chat(chat, Some(target), cx);
        assert_eq!(v.states[&chat].pending_reveal, Some(target));
        v.close_tab(chat, cx);
        assert_eq!(v.states[&chat].pending_reveal, None);
        assert_eq!(v.active(), Some(harness.chat));
        assert_eq!(v.session.active_tab, Some(harness.chat.to_string()));
        v.apply_event(UiEvent::Loaded(chat, Ok(Box::default())), cx);
        assert!(!v.states[&chat].loaded);
        v.open_chat(chat, None, cx);
    });
    wait(&view, cx, |v| v.states[&chat].loaded);
}

#[gpui::test]
fn browser_directives_show_only_the_action_in_assistant_replies(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let header = chat_answer("Chat A", Uuid::nil(), QuestionReply::Answer("One file."));
    let directive = "::browser-complete{title=\"Opened the page\"}";
    let message = |role, body: &str| Message {
        id: Uuid::new_v4(),
        chat_id: chat,
        role,
        body: body.into(),
        created_at: chrono::Utc::now(),
    };
    let reply = message(MessageRole::Assistant, &format!("{directive}\n\nReady."));
    let typed = message(MessageRole::User, &format!("{header}\n\n{directive}"));
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.displayed_response(&reply).0,
            "_Opened the page_\n\nReady."
        );
        // No stored origin: the same header and directive are the user's own words.
        assert_eq!(v.displayed_response(&typed).0, typed.body);
    });
    // A shortened reply keeps the whole-answer prefix, which is cleaned too.
    view.update(cx, |v, _| {
        v.show_shortened_for_test(&reply, "Short.");
        v.rewriting.sources.insert(reply.id, "Ready.".into());
        assert_eq!(
            v.displayed_response(&reply).0,
            "_Opened the page_\n\nShort."
        );
    });
}
