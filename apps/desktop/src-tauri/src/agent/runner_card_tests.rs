//! Every kind of card a session raises, answered through the one path (`AgentSessions::answer_card`)
//! from each place that can show it.

use super::*;
use crate::agent::api::{CardLook, CARDS_STOPPED, CARD_ANSWER, CARD_VIEW};
use crate::agent::cards::{
    CardChoice, CardEnd, CardKind, CardPlace, CardReply, CardView, OpenCard, ALREADY_ANSWERED,
};
use crate::ipc::STOPPED_TEXT;

fn places() -> [CardPlace; 2] {
    [
        CardPlace::Room,
        CardPlace::Device {
            name: "Desk".into(),
        },
    ]
}

fn chose(choice: CardChoice) -> CardReply {
    CardReply::Chose(choice)
}

/// Answer from `place`.
fn give(h: &Harness, card: &str, reply: CardReply, place: &CardPlace) -> Result<CardEnd, String> {
    h.sessions
        .answer_card("w", CHAT, card, &reply, place.clone())
        .map_err(|e| e.0)
}

/// The next card the chat shows.
fn opened(h: &mut Harness) -> OpenCard {
    let event = h.next(CHAT, "a card", |e| {
        crate::agent::cards::opening(e).is_some()
    });
    h.sessions
        .card_opened(CHAT, &event)
        .expect("the card is open")
}

/// How the card closed, as every place that shows it hears it: the first closing of it, and nothing
/// else about how it ended after it.
fn closed(h: &mut Harness, card: &str) -> (CardEnd, Option<CardPlace>) {
    loop {
        let event = h.next(CHAT, "the card closed", |_| true);
        if let Some(c) = h.sessions.card_closed(CHAT, &event) {
            if c.id == card {
                return (c.end, c.place);
            }
        }
    }
}

fn choices(card: &OpenCard) -> Vec<CardChoice> {
    card.view.offers.iter().map(|o| o.choice).collect()
}

/// A second answer, from anywhere, changes nothing.
fn nothing_left(h: &Harness, card: &str) {
    for place in places() {
        for choice in [CardChoice::Yes, CardChoice::No, CardChoice::Always] {
            assert_eq!(
                give(h, card, chose(choice), &place),
                Err(ALREADY_ANSWERED.into())
            );
        }
    }
    assert!(h.sessions.open_cards("w", CHAT).is_empty());
}

#[test]
fn a_permission_is_answered_from_each_place() {
    use CardChoice::{Always, ForChat, No, Yes};
    let mut kept = Vec::new();
    for place in places() {
        for (choice, end) in [
            (Yes, CardEnd::Allowed),
            (ForChat, CardEnd::AllowedForChat),
            (Always, CardEnd::AlwaysAllowed),
            (No, CardEnd::Denied),
        ] {
            let mut h = Harness::new(&["permission-allow"], "normal");
            let store = Arc::new(FakeApprovals::default());
            h.sessions.ports().set_approvals(store.clone());
            h.start(CHAT);
            h.send(CHAT, "go");
            // an edit: no rule to keep
            let edit = opened(&mut h);
            assert_eq!((edit.kind, edit.shell), (CardKind::Permission, false));
            assert_eq!(choices(&edit), [Yes, No]);
            assert!(give(&h, &edit.id, chose(Always), &place).is_err());
            assert_eq!(
                h.sessions.open_cards("w", CHAT).len(),
                1,
                "an answer it does not take leaves it open"
            );
            give(&h, &edit.id, chose(Yes), &place).unwrap();
            // a shell command, with its rule shown
            let shell = opened(&mut h);
            assert!(shell.shell);
            assert_eq!(choices(&shell), [Yes, ForChat, Always, No]);
            let shown = serde_json::to_string(&shell.view).unwrap();
            assert!(shown.contains("Without asking again"), "{shown}");
            assert_eq!(give(&h, &shell.id, chose(choice), &place), Ok(end.clone()));
            nothing_left(&h, &shell.id);
            assert_eq!(closed(&mut h, &shell.id), (end, Some(place.clone())));
            let saved = store.shell.lock().clone();
            assert_eq!(saved.len(), usize::from(choice == Always));
            kept.extend(saved.into_iter().map(|(_, rules)| rules));
        }
    }
    // a lasting yes is the same entry of the store wherever it was given
    assert_eq!(kept.len(), 2);
    assert!(!kept[0].is_empty());
    assert_eq!(kept[0], kept[1]);
}

#[test]
fn what_cannot_be_kept_is_allowed_once() {
    let mut h = Harness::new(&["permission-allow"], "normal");
    let port = Arc::new(FakeApprovals::default());
    port.fail_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    h.sessions.ports().set_approvals(port);
    h.start(CHAT);
    h.send(CHAT, "go");
    let edit = opened(&mut h);
    give(&h, &edit.id, chose(CardChoice::Yes), &CardPlace::Room).unwrap();
    let shell = opened(&mut h);
    let end = give(&h, &shell.id, chose(CardChoice::Always), &CardPlace::Room);
    assert_eq!(end, Ok(CardEnd::AllowedOnce));
    h.wait_until("the command was allowed", || {
        h.log("stdin.log").matches("\"behavior\":\"allow\"").count() == 2
    });
}

#[test]
fn a_question_is_answered_from_each_place() {
    for place in places() {
        for (reply, end) in [
            (
                CardReply::Picked(vec![vec![1], vec![0, 2]]),
                CardEnd::Answered {
                    text: "Blue; Apple, Fig".into(),
                },
            ),
            (chose(CardChoice::No), CardEnd::Skipped),
        ] {
            let mut h = Harness::new(&["question-answered"], "normal");
            h.start(CHAT);
            h.send(CHAT, "ask");
            let card = opened(&mut h);
            assert_eq!((card.kind, card.questions.len()), (CardKind::Question, 2));
            assert_eq!(card.view.title, "Question 1 of 2: Color");
            // one of two questions is no answer to the card
            assert!(give(&h, &card.id, chose(CardChoice::Option(1)), &place).is_err());
            assert_eq!(give(&h, &card.id, reply, &place), Ok(end.clone()));
            nothing_left(&h, &card.id);
            assert_eq!(closed(&mut h, &card.id), (end, Some(place.clone())));
        }
    }
}

#[test]
fn a_python_run_is_answered_from_each_place() {
    use CardChoice::{ForChat, No, Yes};
    for place in places() {
        for (choice, end, approved) in [
            (Yes, CardEnd::Allowed, true),
            (ForChat, CardEnd::AllowedForChat, true),
            (No, CardEnd::Denied, false),
        ] {
            let mut h = Harness::new(&FOUR_TURNS, "normal");
            h.sessions
                .ports()
                .set_approvals(Arc::new(FakeApprovals::default()));
            let session = idle_session(&mut h);
            let w = waiting(approve_call(&session, &["JIRA_TOKEN"], "d"));
            let card = opened(&mut h);
            assert_eq!(card.kind, CardKind::Run);
            assert_eq!(card.view.title, "Python run uses JIRA_TOKEN");
            assert_eq!(choices(&card), [Yes, ForChat, No]);
            let shown = serde_json::to_string(&card.view).unwrap();
            for part in ["print(1)", "requests", "a.csv", "to any host"] {
                assert!(shown.contains(part), "{part}: {shown}");
            }
            assert_eq!(give(&h, &card.id, chose(choice), &place), Ok(end.clone()));
            assert_eq!(
                matches!(waited(w, 2000), Waited::Answered(CardAnswer::Approved)),
                approved
            );
            nothing_left(&h, &card.id);
            assert_eq!(closed(&mut h, &card.id), (end, Some(place.clone())));
        }
    }
}

fn row(name: &str, exists: bool) -> SecretRow {
    SecretRow {
        name: name.into(),
        reason: "to read the board".into(),
        hint: None,
        exists,
        update: false,
    }
}

#[test]
fn a_stored_secret_is_granted_from_each_place_and_one_that_is_not_waits_for_its_value() {
    use CardChoice::{Mute, No, Yes};
    for place in places() {
        for (choice, end) in [
            (Yes, CardEnd::Saved),
            (No, CardEnd::Skipped),
            (Mute, CardEnd::Skipped),
        ] {
            let mut h = Harness::new(&FOUR_TURNS, "normal");
            let port = Arc::new(FakeApprovals::default());
            h.sessions.ports().set_approvals(port.clone());
            let session = idle_session(&mut h);
            let (id, _w) = session
                .ask_secrets(&[row("NEW_KEY", false), row("OLD_KEY", true)])
                .unwrap();
            let card = opened(&mut h);
            assert_eq!((card.kind, &card.id), (CardKind::Secret, &id));
            assert_eq!(card.view.wants, ["NEW_KEY"]);
            assert_eq!(choices(&card), [No, Mute], "a value is not typed here");
            let shown = serde_json::to_string(&card.view).unwrap();
            assert!(shown.contains("Settings > Server > Secrets"), "{shown}");
            // the value is entered on a paired desktop
            let wanted = h.sessions.wanted_secrets();
            assert_eq!(wanted.len(), 1);
            assert!(wanted[0].asks && wanted[0].card_id == id);
            assert!(h.sessions.secret_entered("NEW_KEY"));
            assert!(h.sessions.wanted_secrets().is_empty());
            let card = &h.sessions.open_cards("w", CHAT)[0].1;
            assert_eq!(choices(card), [Yes, No, Mute]);
            assert_eq!(card.view.title, "The agent needs OLD_KEY");
            assert_eq!(give(&h, &id, chose(choice), &place), Ok(end.clone()));
            let granted = port
                .approved
                .lock()
                .iter()
                .any(|(_, n)| n == &["grant:OLD_KEY"]);
            assert_eq!(granted, choice == Yes);
            nothing_left(&h, &id);
            assert_eq!(closed(&mut h, &id), (end, Some(place.clone())));
        }
    }
}

#[test]
fn the_last_value_closes_the_card_for_every_place() {
    let mut h = Harness::new(&FOUR_TURNS, "normal");
    let session = idle_session(&mut h);
    let (id, w) = session.ask_secrets(&[row("NEW_KEY", false)]).unwrap();
    opened(&mut h);
    assert!(!h.sessions.secret_entered("OTHER_KEY"));
    assert!(h.sessions.secret_entered("NEW_KEY"));
    assert_eq!(closed(&mut h, &id), (CardEnd::Saved, None));
    assert!(matches!(
        waited(w, 2000),
        Waited::Answered(CardAnswer::Said { ok: true, .. })
    ));
}

/// A feature with one card, as `skills` answers for its own.
fn feature(h: &Harness, open: Arc<parking_lot::Mutex<Option<CardEnd>>>) {
    let (seen, shown) = (Arc::clone(&open), open);
    h.sessions
        .points()
        .provide_raw(&CARD_VIEW, "probe", move |ask| {
            (ask.card_id == "r1").then(|| match &*shown.lock() {
                None => CardLook::Open(CardView {
                    title: "New skill water".into(),
                    offers: [CardChoice::Yes, CardChoice::No]
                        .map(|choice| crate::agent::cards::CardOffer {
                            choice,
                            label: "x".into(),
                        })
                        .to_vec(),
                    ..CardView::default()
                }),
                Some(end) => CardLook::Ended(end.clone()),
            })
        });
    h.sessions
        .points()
        .provide_raw(&CARD_ANSWER, "probe", move |ask| {
            (ask.card.card_id == "r1").then(|| {
                let end = match ask.choice {
                    CardChoice::Yes => CardEnd::Allowed,
                    _ => CardEnd::Denied,
                };
                *seen.lock() = Some(end.clone());
                Ok(end)
            })
        });
}

#[test]
fn a_features_card_is_answered_from_each_place_and_outlives_its_call() {
    for place in places() {
        let mut h = Harness::new(&FOUR_TURNS, "normal");
        let session = idle_session(&mut h);
        let open = Arc::default();
        feature(&h, Arc::clone(&open));
        let w = session.wait_card("r1", "skill_create", None);
        let card = opened(&mut h);
        assert_eq!(card.kind, CardKind::Review);
        assert_eq!(card.view.title, "New skill water");
        // its call answers "still waiting": the card stays
        assert_eq!(waited(w, 20), Waited::StillWaiting);
        let gone = h.next(CHAT, "no longer waited on", |e| {
            matches!(e, AgentEvent::CardWaiting { waiting: false, .. })
        });
        assert_eq!(h.sessions.card_closed(CHAT, &gone), None);
        assert_eq!(h.sessions.open_cards("w", CHAT).len(), 1);
        assert_eq!(
            give(&h, "r1", chose(CardChoice::Yes), &place),
            Ok(CardEnd::Allowed)
        );
        nothing_left(&h, "r1");
        assert_eq!(
            closed(&mut h, "r1"),
            (CardEnd::Allowed, Some(place.clone()))
        );
        // one its feature no longer knows is over
        let _w = session.wait_card("r2", "skill_create", None);
        h.next(CHAT, "the second card", |e| {
            matches!(e, AgentEvent::CardWaiting { waiting: true, .. })
        });
        assert!(h.sessions.open_cards("w", CHAT).is_empty());
    }
}

/// Two places answer at the same moment: one of them acts, the other is told, and the card closes
/// once with what the first said.
#[test]
fn of_two_answers_at_once_one_counts() {
    let mut h = Harness::new(&FOUR_TURNS, "normal");
    let session = idle_session(&mut h);
    for round in 0..100 {
        // another script each time: an approval is for one
        let w = waiting(approve_call(&session, &["JIRA_TOKEN"], &round.to_string()));
        let card = opened(&mut h);
        let barrier = std::sync::Barrier::new(2);
        let said: Vec<_> = std::thread::scope(|scope| {
            let running: Vec<_> = places()
                .into_iter()
                .zip([CardChoice::Yes, CardChoice::No])
                .map(|(place, choice)| {
                    let (h, barrier, id) = (&h.sessions, &barrier, &card.id);
                    scope.spawn(move || {
                        barrier.wait();
                        h.answer_card("w", CHAT, id, &chose(choice), place.clone())
                            .map(|end| (end, place))
                            .map_err(|e| e.0)
                    })
                })
                .collect();
            running.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let won: Vec<_> = said.iter().filter_map(|r| r.as_ref().ok()).collect();
        let lost: Vec<_> = said.iter().filter_map(|r| r.as_ref().err()).collect();
        assert_eq!((won.len(), lost.len()), (1, 1), "{said:?}");
        assert_eq!(lost[0], ALREADY_ANSWERED);
        let (end, place) = won[0].clone();
        let approved = matches!(waited(w, 2000), Waited::Answered(CardAnswer::Approved));
        assert_eq!(approved, end == CardEnd::Allowed);
        assert_eq!(closed(&mut h, &card.id), (end, Some(place)));
    }
}

/// The chat's own pane answers with its own commands: every copy of the card closes, and none says
/// it was answered somewhere else.
#[test]
fn an_answer_in_the_chats_own_pane_closes_the_other_copies() {
    let mut h = Harness::new(&FOUR_TURNS, "normal");
    let session = idle_session(&mut h);
    let _w = waiting(approve_call(&session, &["JIRA_TOKEN"], "d"));
    let card = opened(&mut h);
    answer(&h, &card.id, SecretRunAnswer::Once).unwrap();
    assert_eq!(closed(&mut h, &card.id), (CardEnd::Allowed, None));
    nothing_left(&h, &card.id);
}

/// Stop closes every card of the chat, whatever raised it, tells the feature that owns one, and ends
/// each call at once.
#[test]
fn stop_closes_every_card() {
    let mut h = Harness::new(&FOUR_TURNS, "normal");
    let session = idle_session(&mut h);
    let open = Arc::new(parking_lot::Mutex::new(None));
    feature(&h, Arc::clone(&open));
    let stopped = Arc::clone(&open);
    h.sessions
        .points()
        .extend_raw(&CARDS_STOPPED, "probe", move |ask| {
            assert_eq!(ask.chat_id, CHAT);
            *stopped.lock() = Some(CardEnd::Gone);
        });
    let run = waiting(approve_call(&session, &["JIRA_TOKEN"], "d"));
    let (secret, asked) = session.ask_secrets(&[row("NEW_KEY", false)]).unwrap();
    let review = session.wait_card("r1", "skill_create", None);
    let cards = h.sessions.open_cards("w", CHAT);
    assert_eq!(
        cards.iter().map(|(_, c)| c.kind).collect::<Vec<_>>(),
        [CardKind::Run, CardKind::Secret, CardKind::Review]
    );
    h.sessions.cancel("w", CHAT).unwrap();
    for w in [run, asked, review] {
        match waited(w, 2000) {
            Waited::Answered(CardAnswer::Said { text, ok: false }) => {
                assert_eq!(text, STOPPED_TEXT)
            }
            other => panic!("{other:?}"),
        }
    }
    for id in [&cards[0].1.id, &secret, "r1"] {
        nothing_left(&h, id);
    }
    let mut ended = Vec::new();
    while ended.len() < 3 {
        let event = h.next(CHAT, "the cards closed", |_| true);
        if let Some(c) = h.sessions.card_closed(CHAT, &event) {
            assert_eq!((c.end, c.place), (CardEnd::Gone, None));
            ended.push(c.id);
        }
    }
    no_note(&h);
}

#[test]
fn a_chat_that_ended_has_no_card_to_answer() {
    let mut h = Harness::new(&FOUR_TURNS, "normal");
    let session = idle_session(&mut h);
    let w = waiting(approve_call(&session, &["JIRA_TOKEN"], "d"));
    let card = opened(&mut h);
    let open = Arc::new(parking_lot::Mutex::new(None));
    feature(&h, Arc::clone(&open));
    h.sessions
        .points()
        .extend_raw(&crate::agent::api::CHAT_ENDED, "probe", move |_| {
            // whoever hears that the wait ended looks at the card at once: it is gone by then
            std::thread::sleep(Duration::from_millis(200));
            *open.lock() = Some(CardEnd::Gone);
        });
    let w2 = session.wait_card("r1", "skill_create", None);
    h.sessions.close("w", CHAT).unwrap();
    for w in [w, w2] {
        assert!(matches!(
            waited(w, 5000),
            Waited::Answered(CardAnswer::Said { ok: false, .. })
        ));
    }
    let mut ended = std::collections::HashSet::new();
    while ended.len() < 2 {
        let event = h.next(CHAT, "the cards closed", |_| true);
        ended.extend(h.sessions.card_closed(CHAT, &event).map(|c| {
            assert_eq!(c.end, CardEnd::Gone);
            c.id
        }));
    }
    assert!(give(&h, &card.id, chose(CardChoice::Yes), &CardPlace::Room).is_err());
    assert!(h.sessions.open_cards("w", CHAT).is_empty());
}
