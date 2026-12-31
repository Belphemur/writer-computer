use super::*;
use crate::agent::cards::{CardKind, READ_ONLY_LABEL};
use crate::agent::events::QuestionOption;
use crate::features::gateway::core::test_support::{card, offers};
use std::collections::BTreeSet;

const ROOM: &str = "!room";
const CHAT: &str = "chat";

fn key(id: &str) -> CardKey {
    (CHAT.into(), id.into())
}

fn view(all: &[(CardChoice, &str)]) -> CardView {
    CardView {
        title: "Permission: Edit".into(),
        blocks: Vec::new(),
        offers: offers(all),
        wants: Vec::new(),
    }
}

/// The card in its room, as message `$<id>`.
fn posted(cards: &mut RoomCards, card: OpenCard) -> Vec<Effect> {
    let id = card.id.clone();
    let out = cards.open(CHAT, ROOM, card);
    assert!(matches!(out.as_slice(), [Effect::Post { .. }]), "{out:?}");
    cards.delivered(&key(&id), format!("${id}"))
}

fn react(cards: &mut RoomCards, id: &str, emoji: &str) -> Option<Vec<Effect>> {
    cards.reacted(CHAT, ROOM, &format!("${id}"), emoji, "$r")
}

fn answer(id: &str, reply: CardReply) -> Vec<Effect> {
    vec![Effect::Answer {
        key: key(id),
        reply,
        user: true,
    }]
}

fn question(n: usize, multi_select: bool) -> Question {
    Question {
        question: "Which?".into(),
        header: "Pick".into(),
        multi_select,
        options: (1..=n)
            .map(|i| QuestionOption {
                label: format!("O{i}"),
                description: String::new(),
                preview: None,
            })
            .collect(),
    }
}

fn questions(id: &str, all: Vec<Question>) -> OpenCard {
    OpenCard {
        view: question_view(&all[0], 1, all.len()),
        questions: all,
        ..card(id, CardKind::Question, CardView::default())
    }
}

/// Every kind of card that is answered with one choice, with the answers it can have.
fn kinds() -> Vec<(CardKind, Vec<(CardChoice, &'static str)>)> {
    use CardChoice::*;
    vec![
        (
            CardKind::Permission,
            vec![
                (Yes, "allow once"),
                (ForChat, "allow in this chat"),
                (Always, "always allow in this project"),
                (No, "deny"),
            ],
        ),
        (
            CardKind::Run,
            vec![
                (Yes, "allow once"),
                (YesStricter, READ_ONLY_LABEL),
                (ForChat, "allow in this chat"),
                (No, "deny"),
            ],
        ),
        (
            CardKind::Secret,
            vec![
                (Yes, "let the agent use it"),
                (No, "not now"),
                (Mute, "don't ask again in this chat"),
            ],
        ),
        (
            CardKind::Review,
            vec![
                (Yes, "create"),
                (YesStricter, "without the network"),
                (No, "refuse"),
            ],
        ),
    ]
}

#[test]
fn every_choice_has_one_reaction_and_words_of_its_own() {
    let mut keys = BTreeSet::new();
    let mut words = BTreeSet::new();
    for f in FACES {
        assert!(keys.insert(bare(f.emoji)), "{}", f.emoji);
        assert!(!f.words.is_empty());
        for word in f.words {
            assert!(words.insert(*word), "{word}");
        }
        // a client may leave the presentation selector out, or put one where there is none
        assert_eq!(of_key(&bare(f.emoji)), Some(f.choice));
        assert_eq!(
            of_key(&format!("{}\u{fe0f}", bare(f.emoji))),
            Some(f.choice)
        );
    }
    for n in 1..=MAX_OPTIONS as u8 {
        assert!(emoji(CardChoice::Option(n)).is_some(), "{n}");
    }
    assert_eq!(emoji(CardChoice::Yes), Some("✅"));
    assert_eq!(emoji(CardChoice::Always), Some("♾️"));
    assert_eq!(emoji(CardChoice::No), Some("❌"));
}

#[test]
fn a_reaction_and_a_word_answer_every_kind_with_each_of_its_choices_and_no_other() {
    for (kind, choices) in kinds() {
        for f in FACES {
            let offered = choices.iter().any(|(c, _)| *c == f.choice);
            let want = offered.then(|| answer("c", CardReply::Chose(f.choice)));
            let fresh = || {
                let mut cards = RoomCards::default();
                let out = posted(&mut cards, card("c", kind, view(&choices)));
                let on_it: Vec<&str> = out
                    .iter()
                    .filter_map(|e| match e {
                        Effect::React { emojis, .. } => Some(emojis.clone()),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                assert_eq!(on_it.len(), choices.len(), "{kind:?}: {on_it:?}");
                assert_eq!(on_it.contains(&f.emoji), offered, "{kind:?} {}", f.emoji);
                cards
            };
            assert_eq!(react(&mut fresh(), "c", f.emoji), want, "{kind:?}");
            for word in f.words {
                let typed = fresh().typed(CHAT, &format!(" {} ", word.to_uppercase()));
                let want = want.clone().map_or(Typed::Message, Typed::Card);
                assert_eq!(typed, want, "{kind:?} {word}");
            }
        }
        // a sentence with such a word in it is a message
        let mut cards = RoomCards::default();
        posted(&mut cards, card("c", kind, view(&choices)));
        assert_eq!(cards.typed(CHAT, "yes, and add a table"), Typed::Message);
    }
}

#[test]
fn of_two_open_cards_a_word_says_which_and_a_reaction_knows() {
    let mut cards = RoomCards::default();
    for id in ["a", "b"] {
        posted(
            &mut cards,
            card(id, CardKind::Permission, view(&kinds()[0].1)),
        );
    }
    let Typed::Card(out) = cards.typed(CHAT, "yes") else {
        panic!("it was given to the agent")
    };
    assert_eq!(
        out,
        [Effect::Say {
            room: ROOM.into(),
            text: WHICH_CARD
        }]
    );
    assert_eq!(cards.typed(CHAT, "how is it going?"), Typed::Message);
    assert_eq!(
        react(&mut cards, "b", "✅"),
        Some(answer("b", CardReply::Chose(CardChoice::Yes)))
    );
    // `b` has its answer: a word is for the other one again
    assert_eq!(
        cards.typed(CHAT, "no"),
        Typed::Card(answer("a", CardReply::Chose(CardChoice::No)))
    );
}

#[test]
fn a_card_takes_one_answer_and_only_in_its_room() {
    let mut cards = RoomCards::default();
    posted(
        &mut cards,
        card("a", CardKind::Permission, view(&kinds()[0].1)),
    );
    assert!(cards.reacted(CHAT, "!other", "$a", "✅", "$r").is_none());
    assert!(cards.reacted("other", ROOM, "$a", "✅", "$r").is_none());
    assert!(cards.reacted(CHAT, ROOM, "$x", "✅", "$r").is_none());
    assert!(react(&mut cards, "a", "👍").is_none());
    assert!(react(&mut cards, "a", "❌").is_some());
    assert!(react(&mut cards, "a", "✅").is_none(), "one answer");
}

#[test]
fn a_closed_card_says_how_it_ended_and_where_when_that_was_elsewhere() {
    let device = || {
        Some(CardPlace::Device {
            name: "Studio".into(),
        })
    };
    for (end, place, words) in [
        (CardEnd::Allowed, Some(CardPlace::Room), "Allowed"),
        (CardEnd::Allowed, device(), "Allowed · Answered on Studio"),
        (
            CardEnd::AlwaysAllowed,
            Some(CardPlace::Room),
            "Always allowed in this project",
        ),
        (CardEnd::Gone, None, "No longer waiting"),
        (CardEnd::NotKept, None, "Not kept: no answer in time"),
    ] {
        let mut cards = RoomCards::default();
        posted(
            &mut cards,
            card("a", CardKind::Permission, view(&kinds()[0].1)),
        );
        let closed = ClosedCard {
            id: "a".into(),
            end,
            place,
        };
        let out = cards.closed(CHAT, &closed);
        let [Effect::Edit {
            body, closes: true, ..
        }] = out.as_slice()
        else {
            panic!("{out:?}")
        };
        assert_eq!(*body, format!("Permission: Edit\n\n{words}"));
        assert!(cards.closed(CHAT, &closed).is_empty(), "once");
        assert_eq!(cards.waiting_chats().count(), 0);
    }
}

#[test]
fn a_card_that_ended_on_its_way_closes_as_soon_as_it_appears() {
    let mut cards = RoomCards::default();
    cards.open(
        CHAT,
        ROOM,
        card("a", CardKind::Permission, view(&kinds()[0].1)),
    );
    let gone = ClosedCard {
        id: "a".into(),
        end: CardEnd::Gone,
        place: None,
    };
    assert!(cards.closed(CHAT, &gone).is_empty());
    assert_eq!(cards.waiting_chats().count(), 0);
    let out = cards.delivered(&key("a"), "$a".into());
    assert!(
        matches!(out.as_slice(), [Effect::Edit { closes: true, .. }]),
        "no reaction on a dead card: {out:?}"
    );
    // given up instead: nobody is told no for a card that is over
    cards.open(CHAT, ROOM, card("b", CardKind::Secret, view(&kinds()[2].1)));
    cards.closed(
        CHAT,
        &ClosedCard {
            id: "b".into(),
            ..gone
        },
    );
    assert!(cards.not_delivered(&key("b")).is_empty());
}

#[test]
fn a_card_that_cannot_be_sent_is_refused_and_a_closed_chat_gives_its_cards_back() {
    let mut cards = RoomCards::default();
    let one = card("a", CardKind::Review, view(&kinds()[3].1));
    cards.open(CHAT, ROOM, one.clone());
    assert_eq!(cards.not_delivered(&key("a")), [refusal(key("a"))]);

    posted(&mut cards, one.clone());
    let (open, out) = cards.close_chat(CHAT);
    assert_eq!(open, std::slice::from_ref(&one));
    assert!(matches!(
        out.as_slice(),
        [Effect::Edit { closes: true, .. }]
    ));
    // it goes on in the chat's next room
    let out = cards.open(CHAT, "!next", one);
    assert!(matches!(&out[..], [Effect::Post { room, .. }] if room == "!next"));
}

#[test]
fn an_answer_that_was_not_taken_leaves_the_card_open_or_says_it_was_lost() {
    let mut cards = RoomCards::default();
    posted(
        &mut cards,
        card("a", CardKind::Permission, view(&kinds()[0].1)),
    );
    react(&mut cards, "a", "✅").unwrap();
    let out = cards.refused(&key("a"), true, 100);
    assert_eq!(
        out,
        [Effect::Say {
            room: ROOM.into(),
            text: NOT_DONE
        }]
    );
    react(&mut cards, "a", "✅").expect("it is open again");
    assert!(cards.refused(&key("a"), false, 100).is_empty());
    assert!(cards.lost(99, "lost").is_empty());
    let out = cards.lost(100, "lost");
    assert!(
        matches!(
            out.as_slice(),
            [
                Effect::Edit { closes: true, .. },
                Effect::Say { text: "lost", .. }
            ]
        ),
        "{out:?}"
    );
}

#[test]
fn a_question_takes_typed_numbers_past_its_reactions_and_refuses_what_is_no_option() {
    let mut cards = RoomCards::default();
    let out = posted(&mut cards, questions("q", vec![question(12, false)]));
    let Some(Effect::React { emojis, .. }) = out.get(1) else {
        panic!("{out:?}")
    };
    assert_eq!(emojis.len(), MAX_OPTIONS + 1, "ten options and skip");
    for wrong in ["0", "13", "1 2", "1a", "O3"] {
        let Typed::Card(out) = cards.typed(CHAT, wrong) else {
            panic!("{wrong} went to the agent")
        };
        assert!(
            matches!(
                out.as_slice(),
                [Effect::Say {
                    text: PICK_NUMBER,
                    ..
                }]
            ),
            "{wrong}: {out:?}"
        );
    }
    assert_eq!(
        cards.typed(CHAT, "12"),
        Typed::Card(answer("q", CardReply::Picked(vec![vec![11]])))
    );

    let mut cards = RoomCards::default();
    posted(&mut cards, questions("q", vec![question(3, true)]));
    assert_eq!(
        cards.typed(CHAT, "1, 3"),
        Typed::Card(answer("q", CardReply::Picked(vec![vec![0, 2]])))
    );
    let mut cards = RoomCards::default();
    posted(&mut cards, questions("q", vec![question(3, true)]));
    assert_eq!(
        cards.typed(CHAT, "skip"),
        Typed::Card(answer("q", CardReply::Chose(CardChoice::No)))
    );
}

#[test]
fn a_long_card_is_shown_whole_ahead_of_it_and_its_title_stays() {
    let mut cards = RoomCards::default();
    let text = "word ".repeat(CARD_MAX_CHARS);
    let long = card(
        "l",
        CardKind::Run,
        CardView {
            title: "Python run uses the network".into(),
            blocks: crate::agent::cards::code("python", &text),
            ..view(&kinds()[1].1)
        },
    );
    let out = cards.open(CHAT, ROOM, long);
    let [Effect::Post { parts, .. }] = out.as_slice() else {
        panic!("{out:?}")
    };
    let (last, lead) = parts.split_last().unwrap();
    assert!(!lead.is_empty() && lead.len() <= MAX_PARTS);
    assert!(parts.iter().all(|p| fits_message(p)));
    assert_eq!(
        lead.concat().matches("word").count(),
        CARD_MAX_CHARS,
        "nothing is left out"
    );
    assert!(last.starts_with("Python run uses the network\n"), "{last}");
    assert!(last.contains(ABOVE) && last.contains("✅ allow once"));
}
