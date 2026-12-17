//! Requests from MCP servers in the window. Synthetic servers and the reserved example domain.
use super::*;
use crate::shell::run_blocks::tests::{Harness, click, wait};
use gpui::{TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

fn choice(value: &str, label: &str) -> Choice {
    Choice {
        value: value.into(),
        label: label.into(),
    }
}

fn field(key: &str, required: bool, kind: FieldKind) -> FormField {
    FormField {
        key: key.into(),
        title: key.into(),
        description: None,
        required,
        kind,
        default: vec![],
    }
}

fn link(id: &str) -> Interaction {
    Interaction {
        id: id.into(),
        title: "Example asks you to open a link".into(),
        kind: InteractionKind::OpenLink(
            LinkRequest::new(
                "Example".into(),
                "Reconnect your account".into(),
                "https://example.com/connect",
                None,
            )
            .unwrap(),
        ),
        deferred: false,
    }
}

fn form(id: &str, fields: Vec<FormField>) -> Interaction {
    Interaction {
        id: id.into(),
        title: "Example asks for your input".into(),
        kind: InteractionKind::Form(FormRequest {
            server: "Example".into(),
            message: "Settings".into(),
            fields,
        }),
        deferred: false,
    }
}

fn operation() -> Vec<FormField> {
    vec![field(
        "operation",
        true,
        FieldKind::Choice(vec![
            choice("purge", "Purge cache"),
            choice("keep", "Keep cache"),
        ]),
    )]
}

/// Show `interaction` and capture whatever the window sends to the provider.
fn show(
    view: &gpui::Entity<ChatsView>,
    chat: Uuid,
    interaction: Interaction,
    cx: &mut VisualTestContext,
) -> mpsc::UnboundedReceiver<Persist> {
    let (sender, sent) = mpsc::unbounded_channel();
    view.update(cx, |v, cx| {
        v.persist = sender;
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
    sent
}

fn replies(sent: &mut mpsc::UnboundedReceiver<Persist>) -> Vec<InteractionResponse> {
    std::iter::from_fn(|| sent.try_recv().ok())
        .filter_map(|write| match write {
            Persist::Respond(_, response) => Some(response),
            _ => None,
        })
        .collect()
}

fn pending(
    view: &gpui::Entity<ChatsView>,
    chat: Uuid,
    cx: &mut VisualTestContext,
) -> Option<String> {
    view.read_with(cx, |v, _| {
        v.states[&chat]
            .pending
            .as_ref()
            .map(|p| p.request.id.clone())
    })
}

fn serial(view: &gpui::Entity<ChatsView>, chat: Uuid, cx: &mut VisualTestContext) -> u64 {
    view.read_with(cx, |v, _| v.states[&chat].pending.as_ref().unwrap().serial)
}

/// Swap in an opener that records the links it is asked to open.
fn record_links(
    view: &gpui::Entity<ChatsView>,
    cx: &mut VisualTestContext,
) -> Rc<RefCell<Vec<String>>> {
    let opened = Rc::new(RefCell::new(vec![]));
    let log = opened.clone();
    view.update(cx, |v, _| {
        v.opener = Rc::new(move |_, url| log.borrow_mut().push(url.to_owned()))
    });
    opened
}

fn type_into(
    view: &gpui::Entity<ChatsView>,
    chat: Uuid,
    index: usize,
    text: &str,
    cx: &mut VisualTestContext,
) {
    view.update(cx, |v, cx| {
        let pending = v.states.get_mut(&chat).unwrap().pending.as_ref().unwrap();
        pending.editors[index].update(cx, |editor, cx| {
            editor.load_draft(
                &Draft {
                    text: text.into(),
                    ..Draft::default()
                },
                cx,
            )
        });
        cx.notify();
    });
    cx.run_until_parked();
}

fn accepted(response: &InteractionResponse) -> &std::collections::BTreeMap<String, FieldValue> {
    let Some(ElicitationReply::Accept(Some(content))) = &response.elicitation else {
        panic!("an accepted form, got {:?}", response.elicitation);
    };
    content
}

#[gpui::test]
fn opening_a_link_opens_exactly_its_url_and_answers_nothing(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let opened = record_links(&view, cx);
    let mut sent = show(&view, chat, link("7"), cx);
    assert!(opened.borrow().is_empty(), "never opened on render");
    click("open-link", cx);
    click("open-link", cx);
    assert_eq!(
        *opened.borrow(),
        ["https://example.com/connect", "https://example.com/connect"]
    );
    assert!(replies(&mut sent).is_empty());
    assert_eq!(pending(&view, chat, cx).as_deref(), Some("7"));
    // A stray yes or no never answers it.
    view.update(cx, |v, cx| v.respond(chat, true, cx));
    assert!(replies(&mut sent).is_empty());

    click("link-finished", cx);
    let answers = replies(&mut sent);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].id, "7");
    assert_eq!(answers[0].elicitation, Some(ElicitationReply::Accept(None)));
    assert!(!answers[0].approved);
    assert_eq!(pending(&view, chat, cx), None);
    assert_eq!(opened.borrow().len(), 2);
}

#[gpui::test]
fn decline_and_dismiss_answer_with_their_own_reply(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let mut sent = show(&view, chat, link("1"), cx);
    click("elicit-decline", cx);
    assert_eq!(
        replies(&mut sent)[0].elicitation,
        Some(ElicitationReply::Decline)
    );
    let mut sent = show(&view, chat, form("2", operation()), cx);
    click("elicit-dismiss", cx);
    assert_eq!(
        replies(&mut sent)[0].elicitation,
        Some(ElicitationReply::Cancel)
    );
}

#[gpui::test]
fn callbacks_belong_to_one_showing_of_a_card(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let opened = record_links(&view, cx);
    let _ = show(&view, chat, link("7"), cx);
    let first = serial(&view, chat, cx);

    // The same transport ID shown again is a different card.
    let mut sent = show(&view, chat, link("7"), cx);
    let second = serial(&view, chat, cx);
    assert_ne!(first, second);
    view.update(cx, |v, cx| {
        v.open_request_link(chat, first, cx);
        v.respond_elicitation(chat, first, Decision::Accept, cx);
        v.choose_form_value(chat, first, "x", "y", false, cx);
    });
    assert!(opened.borrow().is_empty(), "no stale open");
    assert!(replies(&mut sent).is_empty(), "no stale answer");
    assert_eq!(pending(&view, chat, cx).as_deref(), Some("7"));

    // Withdrawn: nothing the card offered still works.
    view.update(cx, |v, cx| {
        v.apply_conversation(
            ConversationEvent::InteractionResolved {
                chat_id: chat,
                id: "7".into(),
            },
            cx,
        );
        v.open_request_link(chat, second, cx);
        v.respond_elicitation(chat, second, Decision::Accept, cx);
    });
    assert_eq!(pending(&view, chat, cx), None);
    assert!(opened.borrow().is_empty());
    assert!(replies(&mut sent).is_empty());

    // Stopped: the turn ends and takes its card with it.
    let mut sent = show(&view, chat, link("7"), cx);
    let third = serial(&view, chat, cx);
    view.update(cx, |v, cx| {
        v.apply_event(
            UiEvent::Queue(QueueEvent::Finished(chat, Err(QueueError::Stopped))),
            cx,
        );
        v.open_request_link(chat, third, cx);
        v.respond_elicitation(chat, third, Decision::Accept, cx);
    });
    assert_eq!(pending(&view, chat, cx), None);
    assert!(opened.borrow().is_empty());
    assert!(replies(&mut sent).is_empty());

    // Double submission: the second finds nothing to answer.
    let mut sent = show(&view, chat, link("7"), cx);
    let fourth = serial(&view, chat, cx);
    view.update(cx, |v, cx| {
        v.respond_elicitation(chat, fourth, Decision::Accept, cx);
        v.respond_elicitation(chat, fourth, Decision::Accept, cx);
        v.respond_elicitation(chat, fourth, Decision::Cancel, cx);
    });
    assert_eq!(replies(&mut sent).len(), 1);
}

#[gpui::test]
fn another_chat_with_the_same_request_id_is_untouched(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let other = harness
        .runtime
        .block_on(harness.services.chats.create_empty_chat())
        .unwrap()
        .id;
    let (view, cx) = harness.open("Answer", cx);
    let opened = record_links(&view, cx);
    view.update(cx, |v, cx| v.open_chat(other, None, cx));
    wait(&view, cx, |v| {
        v.states.get(&other).is_some_and(|s| s.loaded)
    });
    let _ = show(&view, chat, link("7"), cx);
    let in_first = serial(&view, chat, cx);
    let mut sent = show(&view, other, link("7"), cx);
    let in_second = serial(&view, other, cx);
    assert_ne!(in_first, in_second);

    // The first chat's callbacks reach neither card of the other chat.
    view.update(cx, |v, cx| {
        v.open_request_link(other, in_first, cx);
        v.respond_elicitation(other, in_first, Decision::Accept, cx);
        v.respond_elicitation(chat, in_second, Decision::Accept, cx);
        v.open_request_link(chat, in_second, cx);
    });
    assert!(opened.borrow().is_empty());
    assert!(replies(&mut sent).is_empty());
    assert_eq!(pending(&view, other, cx).as_deref(), Some("7"));
    assert_eq!(pending(&view, chat, cx).as_deref(), Some("7"));
    // Each answers only its own.
    view.update(cx, |v, cx| {
        v.respond_elicitation(chat, in_first, Decision::Accept, cx)
    });
    assert_eq!(replies(&mut sent).len(), 1);
    assert_eq!(pending(&view, other, cx).as_deref(), Some("7"));
}

#[gpui::test]
fn an_action_is_never_preselected_even_when_the_server_names_a_default(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let mut fields = operation();
    fields[0].default = vec!["purge".into()];
    let mut sent = show(&view, chat, form("3", fields), cx);
    assert!(cx.debug_bounds("submit-form").is_none(), "no plain Submit");
    assert!(cx.debug_bounds("confirm-choice").is_some());
    view.read_with(cx, |v, _| {
        assert!(v.states[&chat].pending.as_ref().unwrap().answers.is_empty());
    });
    // Confirm is not an action until something is chosen.
    click("confirm-choice", cx);
    assert!(replies(&mut sent).is_empty());
    click("form-option-purge", cx);
    assert!(replies(&mut sent).is_empty(), "choosing sends nothing");
    click("form-option-keep", cx);
    click("form-option-purge", cx);
    click("confirm-choice", cx);
    let answers = replies(&mut sent);
    assert_eq!(answers.len(), 1);
    assert_eq!(
        accepted(&answers[0])["operation"],
        FieldValue::Text("purge".into())
    );
}

#[gpui::test]
fn an_action_that_does_not_fit_falls_back_to_the_ordinary_form(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let long = "Remove every cached copy of everything";
    let fields = vec![field(
        "operation",
        true,
        FieldKind::Choice(vec![choice("purge", long), choice("keep", "Keep")]),
    )];
    show(&view, chat, form("4", fields), cx);
    assert!(cx.debug_bounds("submit-form").is_some());
    assert!(cx.debug_bounds("confirm-choice").is_none());
}

#[gpui::test]
fn text_distinguishes_an_intended_empty_value_from_nothing(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let text = |key: &str, required, min_length| {
        field(
            key,
            required,
            FieldKind::Text {
                min_length,
                max_length: None,
                format: None,
            },
        )
    };
    let mut preset = text("preset", false, None);
    preset.default = vec![String::new()];
    let fields = vec![
        text("note", false, None),
        preset,
        text("name", true, Some(1)),
        text("title", true, None),
    ];
    let mut sent = show(&view, chat, form("5", fields), cx);
    // A required field that may not be empty offers no way to send nothing.
    assert!(cx.debug_bounds("form-empty-name").is_none());
    type_into(&view, chat, 2, "Ada", cx);

    // A required field still needs a value, even if it may be empty.
    click("submit-form", cx);
    assert!(replies(&mut sent).is_empty(), "title is required");
    // Below the fold of this small card, so use its callback directly.
    let card = serial(&view, chat, cx);
    view.update(cx, |v, cx| {
        v.choose_form_value(chat, card, "title", "", false, cx)
    });
    click("submit-form", cx);
    // The valid empty default arrives set; the untouched optional field is left out.
    let content = accepted(&replies(&mut sent)[0]).clone();
    assert_eq!(content["preset"], FieldValue::Text(String::new()));
    assert_eq!(content["title"], FieldValue::Text(String::new()));
    assert_eq!(content["name"], FieldValue::Text("Ada".into()));
    assert!(!content.contains_key("note"), "left alone means omitted");

    // The optional value can be set empty, then cleared again.
    let mut sent = show(&view, chat, form("6", vec![text("note", false, None)]), cx);
    click("form-empty-note", cx);
    click("submit-form", cx);
    assert_eq!(
        accepted(&replies(&mut sent)[0])["note"],
        FieldValue::Text(String::new())
    );
    let mut sent = show(&view, chat, form("7", vec![text("note", false, None)]), cx);
    click("form-empty-note", cx);
    click("form-empty-note", cx);
    click("submit-form", cx);
    assert!(accepted(&replies(&mut sent)[0]).is_empty(), "cleared");
    // Typing then deleting is back to unset.
    let mut sent = show(&view, chat, form("8", vec![text("note", false, None)]), cx);
    type_into(&view, chat, 0, "hello", cx);
    type_into(&view, chat, 0, "", cx);
    click("submit-form", cx);
    assert!(accepted(&replies(&mut sent)[0]).is_empty());
}

#[gpui::test]
fn a_form_shows_errors_keeps_edits_and_sends_typed_values(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    let fields = vec![
        field(
            "zone",
            true,
            FieldKind::Choice(vec![choice("z1", "Example"), choice("z2", "Test")]),
        ),
        field(
            "count",
            true,
            FieldKind::Integer {
                minimum: Some(0),
                maximum: Some(10),
            },
        ),
        field("preview", true, FieldKind::Boolean),
        field(
            "regions",
            true,
            FieldKind::Choices {
                options: vec![choice("east", "East"), choice("west", "West")],
                min_items: Some(1),
                max_items: None,
            },
        ),
    ];
    let mut sent = show(&view, chat, form("4", fields), cx);
    view.read_with(cx, |v, _| {
        assert!(!v.states[&chat].pending.as_ref().unwrap().attempted)
    });
    click("submit-form", cx);
    assert!(replies(&mut sent).is_empty(), "an empty form is not sent");
    assert!(view.read_with(cx, |v, _| {
        v.states[&chat].pending.as_ref().unwrap().attempted
    }));

    click("form-option-z1", cx);
    let card = serial(&view, chat, cx);
    view.update(cx, |v, cx| {
        v.choose_form_value(chat, card, "preview", "false", false, cx);
        v.choose_form_value(chat, card, "regions", "east", true, cx);
        // A callback from some other card changes nothing.
        v.choose_form_value(chat, card + 1000, "regions", "west", true, cx);
    });
    type_into(&view, chat, 1, "11", cx);
    click("submit-form", cx);
    assert!(replies(&mut sent).is_empty(), "out of range");
    view.read_with(cx, |v, cx| {
        let pending = v.states[&chat].pending.as_ref().unwrap();
        assert_eq!(pending.editors[1].read(cx).content(), "11");
        assert_eq!(pending.answers["zone"], ["z1"]);
    });
    type_into(&view, chat, 1, "0", cx);
    click("submit-form", cx);
    let content = accepted(&replies(&mut sent)[0]).clone();
    assert_eq!(content["count"], FieldValue::Integer(0));
    assert_eq!(content["preview"], FieldValue::Boolean(false));
    assert_eq!(content["regions"], FieldValue::List(vec!["east".into()]));
}

#[gpui::test]
fn a_long_form_in_a_narrow_window_scrolls_and_keeps_its_actions_in_reach(cx: &mut TestAppContext) {
    use gpui::{MouseMoveEvent, ScrollDelta, ScrollWheelEvent, TouchPhase, point, px, size};
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    cx.simulate_resize(size(px(480.), px(420.)));
    cx.run_until_parked();

    let mut fields: Vec<FormField> = (0..6)
        .map(|n| {
            field(
                &format!("pick{n}"),
                true,
                FieldKind::Choice(vec![choice("a", "Alpha"), choice("b", "Beta")]),
            )
        })
        .collect();
    fields.push(field(
        "last",
        true,
        FieldKind::Integer {
            minimum: Some(0),
            maximum: Some(5),
        },
    ));
    let mut card = form("9", fields);
    if let InteractionKind::Form(request) = &mut card.kind {
        request.message = "A very long explanation that keeps going. ".repeat(60);
        request.server = "A server with a rather long name for this narrow window".into();
        request.fields[0].description = Some("Words ".repeat(80));
    }
    let mut sent = show(&view, chat, card, cx);

    let window = cx.update(|window, _| window.viewport_size());
    let reachable = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect("drawn");
        assert!(
            bounds.left() >= px(0.)
                && bounds.right() <= window.width
                && bounds.top() >= px(0.)
                && bounds.bottom() <= window.height,
            "{selector} is inside the window: {bounds:?} in {window:?}"
        );
    };
    let card_bounds = cx.debug_bounds("interaction-card").expect("the card");
    assert!(
        card_bounds.size.height < window.height * 0.6,
        "the card stays small"
    );
    for action in ["submit-form", "elicit-decline", "elicit-dismiss"] {
        reachable(cx, action);
    }

    // More than fits, so the body scrolls; a wheel over it moves it.
    let max = view.read_with(cx, |v, _| v.states[&chat].interaction_scroll.max_offset().y);
    assert!(max > px(0.), "there was more than fit");
    let body = cx.debug_bounds("interaction-body").unwrap();
    let target = body.center();
    cx.simulate_event(MouseMoveEvent {
        position: target,
        pressed_button: None,
        modifiers: Default::default(),
    });
    for _ in 0..40 {
        cx.simulate_event(ScrollWheelEvent {
            position: target,
            delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
            modifiers: Default::default(),
            touch_phase: TouchPhase::Moved,
        });
    }
    cx.run_until_parked();
    let offset = view.read_with(cx, |v, _| v.states[&chat].interaction_scroll.offset());
    assert!(offset.y < px(0.), "the body scrolled: {offset:?}");

    // The last field is at the bottom now: a click reaches it and keys go there.
    let editor = view.read_with(cx, |v, _| {
        v.states[&chat].pending.as_ref().unwrap().editors[6].clone()
    });
    let body = cx.debug_bounds("interaction-body").unwrap();
    cx.simulate_click(
        point(body.center().x, body.bottom() - px(24.)),
        Default::default(),
    );
    cx.run_until_parked();
    cx.simulate_input("9");
    cx.run_until_parked();
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.content()),
        "9",
        "the clicked field has focus and takes input"
    );

    // A failed submit shows its errors and still leaves every action in reach.
    click("submit-form", cx);
    assert!(replies(&mut sent).is_empty());
    assert!(view.read_with(cx, |v, _| {
        v.states[&chat].pending.as_ref().unwrap().attempted
    }));
    for action in ["submit-form", "elicit-decline", "elicit-dismiss"] {
        reachable(cx, action);
    }
    let card_bounds = cx.debug_bounds("interaction-card").expect("the card");
    assert!(card_bounds.bottom() <= window.height);
}

#[gpui::test]
fn a_notice_is_shown_without_ending_the_turn(cx: &mut TestAppContext) {
    let mut harness = Harness::new();
    let chat = harness.chat;
    let (view, cx) = harness.open("Answer", cx);
    view.update(cx, |v, cx| {
        v.apply_conversation(
            ConversationEvent::Notice {
                chat_id: chat,
                text: "Cancelled a request.".into(),
            },
            cx,
        );
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.states[&chat].error.clone())
            .as_deref(),
        Some("Cancelled a request.")
    );
}
