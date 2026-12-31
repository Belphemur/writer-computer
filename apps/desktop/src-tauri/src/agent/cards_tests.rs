//! The registry of open cards and the shape of what is shown. Answers through a real session are in
//! `runner_card_tests.rs`.

use super::*;
use serde_json::json;

fn permission(id: &str) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id: id.into(),
        tool_call_id: Some("t".into()),
        tool: "Bash".into(),
        input: json!({"command": "ls"}),
        display_name: None,
        description: None,
        decision_reason: None,
        suggestions: Vec::new(),
        by: None,
        foreign: false,
    }
}

fn resolved(id: &str) -> AgentEvent {
    AgentEvent::PermissionResolved {
        request_id: id.into(),
        resolution: PermissionResolution::Allowed,
    }
}

fn waiting(id: &str, waiting: bool) -> AgentEvent {
    AgentEvent::CardWaiting {
        card_id: id.into(),
        waiting,
        command: waiting.then(|| "skill_create".into()),
        tool_call_id: None,
    }
}

fn answered(id: &str, end: CardEnd, place: CardPlace) -> AgentEvent {
    AgentEvent::CardAnswered {
        card_id: id.into(),
        end,
        place,
    }
}

fn desk() -> CardPlace {
    CardPlace::Device {
        name: "Desk".into(),
    }
}

fn ended() -> AgentEvent {
    AgentEvent::SessionEnded {
        reason: crate::agent::events::SessionEndReason::VaultSwitched,
        exit_code: None,
        signal: None,
    }
}

#[test]
fn every_kind_is_registered_once() {
    let kinds: std::collections::HashSet<_> = CARD_KINDS.iter().map(|k| k.kind).collect();
    assert_eq!(kinds.len(), CARD_KINDS.len());
    assert_eq!(kinds.len(), 5);
}

#[test]
fn a_card_is_open_until_what_closes_it_goes_out() {
    let mut open = OpenCards::default();
    assert_eq!(open.observe(permission("a")), Some(permission("a")));
    assert_eq!(open.observe(permission("b")), Some(permission("b")));
    assert_eq!(open.events(), [permission("a"), permission("b")]);
    // answered in the chat's own pane: nobody claimed it, so nothing is added
    assert_eq!(open.observe(resolved("a")), Some(resolved("a")));
    assert_eq!(open.events(), [permission("b")]);
    assert_eq!(
        open.claim("a", CardPlace::Room),
        Err(ALREADY_ANSWERED.into())
    );
    // the same card said again is the same card
    open.observe(permission("b"));
    assert_eq!(open.events().len(), 1);
}

#[test]
fn a_claimed_card_ends_with_the_answers_own_words_before_what_closes_it() {
    let mut open = OpenCards::default();
    open.observe(permission("a"));
    assert_eq!(open.claim("a", desk()), Ok(permission("a")));
    assert_eq!(
        open.claim("a", CardPlace::Room),
        Err(ALREADY_ANSWERED.into()),
        "one answer at a time"
    );
    assert_eq!(open.observe(resolved("a")), None, "held");
    assert_eq!(
        open.settle("a", Some(CardEnd::AlwaysAllowed)),
        [answered("a", CardEnd::AlwaysAllowed, desk()), resolved("a")]
    );
    assert!(open.events().is_empty());
}

#[test]
fn an_answer_that_failed_leaves_the_card_open_unless_it_ended_meanwhile() {
    let mut open = OpenCards::default();
    open.observe(permission("a"));
    open.claim("a", desk()).unwrap();
    assert!(open.settle("a", None).is_empty());
    assert_eq!(open.events(), [permission("a")]);
    // the user stopped the chat while the answer was being given
    open.claim("a", CardPlace::Room).unwrap();
    open.observe(resolved("a"));
    assert_eq!(open.settle("a", None), [resolved("a")]);
    assert!(open.events().is_empty());
}

#[test]
fn a_features_card_outlives_its_waiting_call() {
    let mut open = OpenCards::default();
    open.observe(waiting("r", true));
    assert_eq!(
        open.observe(waiting("r", false)),
        Some(waiting("r", false)),
        "the feature is asked whether it still waits for the user"
    );
    assert_eq!(open.events().len(), 1);
    // answered: the end of the wait follows the answer
    open.claim("r", CardPlace::Room).unwrap();
    assert_eq!(open.observe(waiting("r", false)), None);
    assert_eq!(
        open.settle("r", Some(CardEnd::Allowed)),
        [
            answered("r", CardEnd::Allowed, CardPlace::Room),
            waiting("r", false)
        ]
    );
    // a wait on a card of this module's own is no card
    let own = AgentEvent::CardWaiting {
        card_id: "run".into(),
        waiting: true,
        command: None,
        tool_call_id: None,
    };
    assert!(opening(&own).is_none());
}

#[test]
fn the_end_of_the_chat_closes_every_card_but_one_being_answered() {
    let mut open = OpenCards::default();
    open.observe(permission("a"));
    open.observe(permission("b"));
    open.claim("b", desk()).unwrap();
    assert_eq!(open.observe(ended()), Some(ended()));
    assert_eq!(open.events(), [permission("b")]);
    assert_eq!(
        open.settle("b", Some(CardEnd::Denied)),
        [answered("b", CardEnd::Denied, desk())]
    );
    assert!(open.events().is_empty());
}

#[test]
fn the_list_is_bounded_and_never_loses_a_claimed_card() {
    let mut open = OpenCards::default();
    open.observe(permission("first"));
    open.claim("first", desk()).unwrap();
    for i in 0..(MAX_OPEN + 5) {
        open.observe(waiting(&format!("r{i}"), true));
    }
    assert_eq!(open.events().len(), MAX_OPEN);
    assert!(open.event("first").is_some());
    assert!(open.event("r0").is_none());
    // nor one that says itself when it closes, while there is a feature's card to let go
    let mut open = OpenCards::default();
    open.observe(permission("old"));
    for i in 0..(MAX_OPEN + 5) {
        open.observe(waiting(&format!("r{i}"), true));
    }
    assert!(open.event("old").is_some());
}

fn question(options: usize, multi: bool) -> Question {
    Question {
        question: "Which?".into(),
        header: "Pick".into(),
        options: (1..=options)
            .map(|i| crate::agent::events::QuestionOption {
                label: format!("o{i}"),
                description: if i == 1 {
                    "the first".into()
                } else {
                    "".into()
                },
                preview: None,
            })
            .collect(),
        multi_select: multi,
    }
}

#[test]
fn a_question_numbers_its_options_and_offers_ten() {
    let view = question_view(&question(12, true), 2, 3);
    assert_eq!(view.title, "Question 2 of 3: Pick");
    let CardBlock::Text { text } = &view.blocks[1] else {
        panic!("the options")
    };
    assert!(text.starts_with("1. o1 — the first\n2. o2\n"), "{text}");
    assert!(text.ends_with("12. o12"));
    let choices: Vec<_> = view.offers.iter().map(|o| o.choice).collect();
    assert_eq!(choices.len(), MAX_OPTIONS + 2);
    assert_eq!(choices[9], CardChoice::Option(10));
    assert_eq!(choices[10..], [CardChoice::Yes, CardChoice::No]);
    let one = question_view(&question(2, false), 1, 1);
    assert_eq!(one.title, "Question: Pick");
    assert!(!one.offers.iter().any(|o| o.choice == CardChoice::Yes));
}

#[test]
fn only_options_there_are_answer_and_each_question_has_one() {
    let two = [question(3, false), question(3, true)];
    let ok = picked_answers(&two, &[vec![1], vec![0, 2]]).unwrap();
    assert_eq!(ok[0].answers, ["o2"]);
    assert_eq!(ok[1].answers, ["o1", "o3"]);
    assert_eq!(answers_text(&ok), "o2; o1, o3");
    for bad in [
        vec![vec![1]],
        vec![vec![], vec![0]],
        vec![vec![0, 1], vec![0]],
        vec![vec![3], vec![0]],
    ] {
        assert!(picked_answers(&two, &bad).is_err(), "{bad:?}");
    }
}

#[test]
fn hidden_characters_are_marked_and_said() {
    let blocks = code("python", "print('a')\u{202e}");
    assert_eq!(blocks[0], text(HIDDEN_TEXT));
    assert!(
        matches!(&blocks[1], CardBlock::Code { text, .. } if text.contains("⟨U+202E⟩")),
        "{blocks:?}"
    );
    assert_eq!(code("python", "print('a')").len(), 1);
}

#[test]
fn the_wire_keeps_its_shape() {
    for (reply, wire) in [
        (
            CardReply::Chose(CardChoice::ForChat),
            json!({"chose": "for-chat"}),
        ),
        (
            CardReply::Chose(CardChoice::Option(3)),
            json!({"chose": {"option": 3}}),
        ),
        (
            CardReply::Picked(vec![vec![0], vec![1, 2]]),
            json!({"picked": [[0], [1, 2]]}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&reply).unwrap(), wire);
        assert_eq!(serde_json::from_value::<CardReply>(wire).unwrap(), reply);
    }
    assert_eq!(
        serde_json::to_value(answered("a", CardEnd::AllowedOnce, desk())).unwrap(),
        json!({"type": "card-answered", "cardId": "a", "end": {"type": "allowed-once"},
            "place": {"type": "device", "name": "Desk"}})
    );
}
