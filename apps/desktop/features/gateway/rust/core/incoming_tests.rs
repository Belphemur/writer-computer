//! Pictures and PDFs of a room on their way to its chat, through the whole engine with the fake
//! transport and the fake agent: nothing here reaches a network or starts a program.

use super::super::agent::AgentNotification;
use super::super::test_support::{ask, closed, FakeFile, Harness};
use super::super::tests::{new_chat, pair_and_ready, sent_in};
use super::super::transport::{TransportErrorKind, TransportEvent};
use super::{message_id, QUIET_MS};
use crate::agent::cards::CardEnd;
use crate::agent::files::{FileKind, FileRefused};
use crate::features::HostGuard;
use std::time::Duration;

const ALICE: &str = "@alice:m.example";
const BOB: &str = "@bob:m.example";
const T: u64 = 1_000;
const MIB: usize = 1024 * 1024;
/// In captions and bytes: nothing that is logged or that is an event may have it.
const MARKER: &str = "zqMARKERqz";

fn png() -> Vec<u8> {
    [b"\x89PNG\r\n\x1a\n", MARKER.as_bytes()].concat()
}

fn pdf() -> Vec<u8> {
    [b"%PDF-1.7\n", MARKER.as_bytes()].concat()
}

fn picture(room: &str, caption: &str, id: &str) -> TransportEvent {
    Harness::file(room, ALICE, caption, id, FileKind::Image)
}

fn text(room: &str, body: &str) -> TransportEvent {
    Harness::bound_message(room, ALICE, body)
}

/// The same file, said to be of this size.
fn sized(event: TransportEvent, size: usize) -> TransportEvent {
    let TransportEvent::Attachment { message, file } = event else {
        unreachable!()
    };
    let file = file.map(|mut f| {
        f.size = Some(size as u64);
        f
    });
    TransportEvent::Attachment { message, file }
}

/// The texts the agent got, each with how many files came with it.
fn sent(h: &Harness) -> Vec<(String, usize)> {
    let files = h.agent.sent_files();
    let texts = h.agent.sends().into_iter().map(|(_, text)| text);
    texts.zip(files.iter().map(|(_, f)| f.len())).collect()
}

fn lines(h: &Harness, room: &str) -> Vec<String> {
    sent_in(h, room)
}

fn one(text: &str, files: usize) -> Vec<(String, usize)> {
    vec![(text.to_string(), files)]
}

/// A paired user with one chat; its id and its room.
fn with_chat() -> (Harness, String, String) {
    let mut h = pair_and_ready();
    let (chat, room) = new_chat(&mut h, T, "");
    (h, chat, room)
}

#[test]
fn a_picture_and_a_pdf_go_to_the_agent_with_their_words_as_one_message() {
    let (mut h, chat, room) = with_chat();
    h.transport.put_file("$one", FakeFile::Bytes(png()));
    h.transport.put_file("$two", FakeFile::Bytes(pdf()));
    h.push(picture(&room, "look at this", "$one"), T + 1);
    h.push(
        Harness::file(&room, ALICE, "", "$two", FileKind::Document),
        T + 2,
    );
    assert!(h.transport.fetches().is_empty(), "more may come");
    // the text goes with them, and they do not wait any longer
    h.push(text(&room, "and compare"), T + 3);
    h.drain_until(T + 3, |h| !h.agent.sends().is_empty());
    assert_eq!(sent(&h), one("look at this\n\nand compare", 2));
    let (id, files) = h.agent.sent_files().remove(0);
    assert_eq!(id, message_id(&room, "$one"), "the event names the message");
    assert!(uuid::Uuid::parse_str(&id).is_ok());
    assert_eq!((&files[0].bytes, &files[1].bytes), (&png(), &pdf()));
    let day = crate::local_time::local_day((T + 3) as i64);
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let (photo, document) = (format!("photo-{day}-1"), format!("document-{day}-2"));
    assert_eq!(names, [photo, document], "Writer's names");
    let asked = [FileKind::Image, FileKind::Document];
    assert_eq!(h.agent.asked_for()[0], asked, "the model, before a fetch");
    assert!(h.engine.state().chats[&chat].running);
    assert!(lines(&h, &room).is_empty());
    assert!(!h.engine.has_live_state());
}

#[test]
fn a_picture_alone_goes_when_no_other_follows() {
    let (mut h, _, room) = with_chat();
    for id in ["$a", "$b", "$c"] {
        h.transport.put_file(id, FakeFile::Bytes(png()));
    }
    h.push(picture(&room, "", "$a"), T);
    h.tick(T + QUIET_MS - 1);
    assert!(h.engine.has_live_state(), "the worker goes on for it");
    // each one is waited for again
    h.push(picture(&room, "", "$b"), T + QUIET_MS - 1);
    h.tick(T + QUIET_MS + 1);
    assert!(h.transport.fetches().is_empty());
    let end = T + 2 * QUIET_MS;
    h.tick(end);
    h.drain_until(end, |h| !h.agent.sends().is_empty());
    assert_eq!(sent(&h), one("", 2));
    // the next one is a message of its own
    h.push(picture(&room, "", "$c"), end + 1);
    h.tick(end + 1 + QUIET_MS);
    h.drain_until(end + 1 + QUIET_MS, |h| h.agent.sends().len() == 2);
    assert_eq!(sent(&h)[1], (String::new(), 1));
}

/// A text for the agent keeps its place behind a picture; nothing else of the room waits for one.
#[test]
fn a_slow_picture_holds_back_only_what_was_said_after_it() {
    let (mut h, chat, room) = with_chat();
    let (_, other) = new_chat(&mut h, T, "");
    h.transport.put_file("$slow", FakeFile::Waits);
    h.push(picture(&room, "the first", "$slow"), T);
    h.tick(T + QUIET_MS);
    let now = T + QUIET_MS + 1;
    h.drain_until(now, |h| h.transport.fetching().0 == 1);
    h.push(text(&room, "the second"), now);
    h.push(text(&room, "the third"), now);
    assert!(h.agent.sends().is_empty());
    h.push(text(&other, "elsewhere"), now);
    assert_eq!(sent(&h), one("elsewhere", 0));
    h.push(text(&room, "!help"), now);
    assert_eq!(lines(&h, &room).len(), 1, "a command is answered");
    // a card that opened is answered, as its word is no message
    h.notify(
        &chat,
        ask("c1", "Edit", serde_json::json!({"a": 1}), false),
        now,
    );
    h.push(text(&room, "yes"), now);
    assert_eq!(h.agent.answers().len(), 1);
    h.transport.put_file("$slow", FakeFile::Bytes(png()));
    h.drain_until(now, |h| h.agent.sends().len() == 4);
    let all = sent(&h);
    assert_eq!(all[1], ("the first".to_string(), 1));
    assert_eq!(all[2], ("the second".to_string(), 0));
    assert_eq!(all[3], ("the third".to_string(), 0));
}

#[test]
fn an_event_that_comes_twice_is_one_message() {
    let (mut h, _, room) = with_chat();
    h.transport.put_file("$a", FakeFile::Bytes(png()));
    for now in [T, T + 1] {
        h.push(picture(&room, "once", "$a"), now);
    }
    h.tick(T + 1 + QUIET_MS);
    h.drain_until(T + 1 + QUIET_MS, |h| !h.agent.sends().is_empty());
    h.push(picture(&room, "once", "$a"), T + 9_000);
    h.run_for(T + 9_000, 5);
    assert_eq!(sent(&h), one("once", 1));
    assert_eq!(h.transport.fetches().len(), 1);
    // and where nothing is remembered of it, the agent knows the message by its id
    assert_eq!(message_id(&room, "$a"), message_id(&room, "$a"));
    assert_ne!(message_id(&room, "$a"), message_id(&room, "$b"));
    assert_ne!(message_id(&room, "$a"), message_id("!elsewhere", "$a"));
    let ids = [message_id(&room, ""), message_id(&room, "")];
    assert_ne!(ids[0], ids[1], "an event with no id is a message each time");
    h.push(
        Harness::bound_message_with_id(&room, ALICE, "words", "$t"),
        T + 20_000,
    );
    assert_eq!(h.agent.sent_files()[1].0, message_id(&room, "$t"));
}

/// Each reason is said once, in the sentence every chat has, and the whole message stays away from
/// the agent.
#[test]
fn a_refusal_is_said_once_and_starts_nothing() {
    let _server = HostGuard::host();
    let heic = [b"\0\0\0\x18ftypheic".as_slice(), &[0; 8]].concat();
    let limit = (20 * MIB) as u64;
    let too_large = FileRefused::TooLarge {
        kind: FileKind::Image,
        limit,
    };
    let words_only = FileRefused::CannotRead {
        model: "Tiny".into(),
        kind: FileKind::Image,
    };
    let bytes = FakeFile::Bytes;
    // what comes, what the agent says before and at the send, how many fetches, the line
    type Case = (
        FakeFile,
        Option<FileRefused>,
        Option<FileRefused>,
        usize,
        String,
    );
    let cannot_read =
        "Tiny cannot read images. Choose another with !model, then send it again.".to_string();
    let cases: Vec<Case> = vec![
        (
            bytes(vec![0; 20 * MIB + 1]),
            None,
            None,
            1,
            format!("{too_large}."),
        ),
        (
            bytes(b"<html>hello</html>".to_vec()),
            None,
            None,
            1,
            format!("{}.", FileRefused::Unsupported),
        ),
        (
            bytes(heic),
            None,
            None,
            1,
            format!("{}.", FileRefused::Heic),
        ),
        // known to read none: nothing is fetched
        (
            bytes(png()),
            Some(words_only.clone()),
            None,
            0,
            cannot_read.clone(),
        ),
        // the first message of a chat whose models nobody knows: yes, and then no
        (bytes(png()), None, Some(words_only), 1, cannot_read),
        (
            bytes(png()),
            None,
            Some(FileRefused::CannotShrink),
            1,
            format!("{}.", FileRefused::CannotShrink),
        ),
        (
            bytes(png()),
            None,
            Some(FileRefused::Io(format!("/vault/{MARKER}: no space"))),
            1,
            "The file could not be saved on the server. Send it again.".into(),
        ),
        (
            FakeFile::Fails(TransportErrorKind::Internal),
            None,
            None,
            1,
            "Could not get that picture. Send it again.".into(),
        ),
    ];
    for (file, before, at_send, fetches, line) in cases {
        let (mut h, _, room) = with_chat();
        h.agent.set_takes_files(before);
        h.agent.refuse_files(at_send);
        h.transport.put_file("$a", file);
        h.push(picture(&room, "look", "$a"), T);
        h.tick(T + QUIET_MS);
        h.drain_until(T + QUIET_MS, |h| !lines(h, &room).is_empty());
        let end = h.run_for(T + QUIET_MS, 5);
        assert_eq!(lines(&h, &room), std::slice::from_ref(&line));
        assert_eq!(h.transport.fetches().len(), fetches, "{line}");
        assert!(h.agent.sends().is_empty(), "{line}");
        assert!(!h.engine.has_live_state(), "{line}");
        h.push(text(&room, "go on"), end);
        assert_eq!(sent(&h), one("go on", 0), "{line}");
    }
}

/// What a message may not hold is said before anything of it is fetched.
#[test]
fn a_size_or_a_number_that_is_too_large_fetches_nothing() {
    let _server = HostGuard::host();
    let size =
        |at: usize, of: usize, mib: usize| (0..of).map(move |i| if i == at { mib } else { 1 });
    let cases: Vec<(Vec<usize>, String)> = vec![
        (
            size(0, 1, 21).collect(),
            "The file is over the 20 MB limit.".into(),
        ),
        (
            size(1, 3, 21).collect(),
            "File 2 of 3: The file is over the 20 MB limit. None of them was sent.".into(),
        ),
        (
            size(0, 11, 1).collect(),
            "At most 10 files in one message.".into(),
        ),
        (vec![16; 4], "The files are over 60 MB together.".into()),
    ];
    for (sizes, line) in cases {
        let (mut h, _, room) = with_chat();
        for (i, mib) in sizes.iter().enumerate() {
            let id = format!("$f{i}");
            h.transport.put_file(&id, FakeFile::Bytes(png()));
            h.push(sized(picture(&room, "", &id), mib * MIB), T + i as u64);
        }
        h.run_for(T, 6);
        assert_eq!(lines(&h, &room), std::slice::from_ref(&line));
        assert!(h.transport.fetches().is_empty(), "{line}");
        assert!(h.agent.sends().is_empty(), "{line}");
    }
    // the sizes were a lie: together they are more than a message may hold
    let (mut h, _, room) = with_chat();
    for i in 0..4 {
        let id = format!("$f{i}");
        let mut large = png();
        large.resize(16 * MIB, 0);
        h.transport.put_file(&id, FakeFile::Bytes(large));
        h.push(sized(picture(&room, "", &id), 1), T);
    }
    h.tick(T + QUIET_MS);
    h.drain_until(T + QUIET_MS, |h| !lines(h, &room).is_empty());
    assert_eq!(lines(&h, &room), ["The files are over 60 MB together."]);
    assert!(h.agent.sends().is_empty());
}

#[test]
fn one_file_that_does_not_come_keeps_the_others_back_and_is_named() {
    let (mut h, _, room) = with_chat();
    h.transport.put_file("$a", FakeFile::Bytes(png()));
    h.push(picture(&room, "both", "$a"), T);
    h.push(
        Harness::file(&room, ALICE, "", "$gone", FileKind::Document),
        T,
    );
    h.tick(T + QUIET_MS);
    h.drain_until(T + QUIET_MS, |h| !lines(h, &room).is_empty());
    assert_eq!(
        lines(&h, &room),
        ["File 2 of 2: Could not get that PDF. Send it again. None of them was sent."]
    );
    assert!(h.agent.sends().is_empty());
}

#[test]
fn nothing_is_fetched_for_who_may_not_write_or_where_no_agent_reads() {
    let (mut h, _, room) = with_chat();
    let changed = |event: TransportEvent, verified: bool, encrypted: bool| {
        let TransportEvent::Attachment { mut message, file } = event else {
            unreachable!()
        };
        message.device_verified = verified;
        message.encrypted = encrypted;
        TransportEvent::Attachment { message, file }
    };
    let image = FileKind::Image;
    h.push(Harness::file(&room, BOB, "hi", "$1", image), T);
    h.push(changed(picture(&room, "hi", "$2"), false, true), T);
    // a room or an event with no encryption is refused, as a text there is
    h.push(changed(picture(&room, "hi", "$3"), true, false), T);
    h.push(picture("!unknown", "hi", "$4"), T);
    h.run_for(T, 5);
    assert!(lines(&h, &room).is_empty() && lines(&h, "!unknown").is_empty());
    let before = lines(&h, "!ctrl").len();
    for i in 0..3 {
        h.push(picture("!ctrl", "!new", &format!("$c{i}")), T + i);
    }
    h.run_for(T, 5);
    assert_eq!(
        lines(&h, "!ctrl")[before..],
        ["Send pictures in a chat's room.".to_string()],
        "once for an album, and its caption is no command"
    );
    assert!(h.transport.fetches().is_empty());
    assert!(h.agent.sends().is_empty());
}

#[test]
fn a_caption_answers_no_card_and_is_no_command() {
    let (mut h, chat, room) = with_chat();
    for id in ["$a", "$b"] {
        h.transport.put_file(id, FakeFile::Bytes(png()));
    }
    let card = ask("c1", "Edit", serde_json::json!({"a": 1}), false);
    h.notify(&chat, card, T);
    h.push(picture(&room, "yes", "$a"), T + 1);
    h.tick(T + 1 + QUIET_MS);
    h.drain_until(T + 1 + QUIET_MS, |h| !h.agent.sends().is_empty());
    assert!(h.agent.answers().is_empty(), "the card still waits");
    assert_eq!(sent(&h), one("yes", 1));
    h.notify(&chat, closed("c1", CardEnd::Denied), T + 4_000);
    h.push(picture(&room, "!stop", "$b"), T + 4_000);
    h.tick(T + 4_000 + QUIET_MS);
    h.drain_until(T + 4_000 + QUIET_MS, |h| h.agent.sends().len() == 2);
    assert_eq!(sent(&h)[1], ("!stop".to_string(), 1));
    assert!(h.agent.cancels().is_empty());
}

/// A value typed under a picture while a card asks for one is as little for the agent as one typed
/// alone.
#[test]
fn a_secret_under_a_picture_is_not_sent() {
    let (mut h, chat, room) = with_chat();
    h.transport.put_file("$a", FakeFile::Bytes(png()));
    h.notify(
        &chat,
        super::super::test_support::wants("s", &["API_KEY"]),
        T,
    );
    let before = lines(&h, &room).len();
    h.push(picture(&room, "sk-abcdefgh12345678", "$a"), T + 1);
    h.run_for(T + 1, 5);
    let said = lines(&h, &room).split_off(before);
    assert_eq!(said.len(), 1);
    assert!(said[0].contains("looks like a secret"));
    assert!(h.transport.fetches().is_empty() && h.agent.sends().is_empty());
}

#[test]
fn a_download_that_never_ends_is_cut_and_said_and_the_room_goes_on() {
    let (mut h, _, room) = with_chat();
    h.engine.set_fetch_time(Duration::from_millis(40));
    h.transport.put_file("$a", FakeFile::Waits);
    h.push(picture(&room, "look", "$a"), T);
    h.tick(T + QUIET_MS);
    let now = T + QUIET_MS;
    h.push(text(&room, "next"), now);
    h.drain_until(now, |h| !h.agent.sends().is_empty());
    assert_eq!(
        lines(&h, &room),
        ["Could not get that picture. Send it again."]
    );
    assert_eq!(sent(&h), one("next", 0));
    assert_eq!(h.transport.fetching().0, 0);
}

#[test]
fn a_failed_attempt_is_made_again_within_the_time_of_the_file() {
    let (mut h, _, room) = with_chat();
    h.engine.set_fetch_time(Duration::from_secs(3));
    h.transport
        .put_file("$a", FakeFile::Fails(TransportErrorKind::Network));
    h.push(picture(&room, "look", "$a"), T);
    h.tick(T + QUIET_MS);
    h.drain_until(T + QUIET_MS, |h| !h.transport.fetches().is_empty());
    h.transport.put_file("$a", FakeFile::Bytes(png()));
    h.drain_until(T + QUIET_MS, |h| !h.agent.sends().is_empty());
    assert_eq!(h.transport.fetches().len(), 2);
    assert!(lines(&h, &room).is_empty());
}

/// Whatever ends the chat here ends what is on its way to it: the fetch stops, and nothing of it is
/// sent or said later.
#[test]
fn a_chat_that_ends_while_a_picture_comes_gets_nothing_of_it() {
    type End = fn(&mut Harness, &str, &str, u64);
    let ends: [(&str, End, &[&str]); 4] = [
        (
            "stop",
            |h, _, room, now| h.push(text(room, "!stop"), now),
            &["Stopped."],
        ),
        (
            "archive",
            |h, _, room, now| h.push(text(room, "!archive"), now),
            &["Archived."],
        ),
        (
            "handed over",
            |h, chat, _, now| {
                h.engine.forget_chat(chat);
                h.drain(now);
            },
            &["Moved to another device. Send !take to get it back. Your last message was not run."],
        ),
        (
            "removed",
            |h, _, _, now| {
                let mut config = h.engine.config().clone();
                config.allowlist.clear();
                h.settings.set_allowlist(&config.allowlist);
                h.engine.set_config(config, now);
                h.drain(now);
            },
            &[],
        ),
    ];
    for (what, end, said) in ends {
        let (mut h, chat, room) = with_chat();
        h.transport.put_file("$a", FakeFile::Waits);
        h.push(picture(&room, "look", "$a"), T);
        h.tick(T + QUIET_MS);
        let now = T + QUIET_MS;
        h.drain_until(now, |h| h.transport.fetching().0 == 1);
        h.push(text(&room, "and this"), now);
        end(&mut h, &chat, &room, now);
        h.drain_until(now, |h| h.transport.fetching().0 == 0);
        // the bytes come after all
        h.transport.put_file("$a", FakeFile::Bytes(png()));
        h.run_for(now, 5);
        assert!(h.agent.sends().is_empty(), "{what}");
        assert_eq!(lines(&h, &room), said, "{what}");
        assert_eq!(h.transport.fetches().len(), 1, "{what}");
    }
}

#[test]
fn a_chat_fetches_one_file_at_a_time_and_the_server_two() {
    let (mut h, _, room) = with_chat();
    let mut rooms = vec![room];
    for _ in 0..3 {
        rooms.push(new_chat(&mut h, T, "").1);
    }
    for (i, room) in rooms.iter().enumerate() {
        for part in ["a", "b"] {
            let id = format!("${i}{part}");
            h.transport.put_file(&id, FakeFile::Waits);
            h.push(picture(room, "", &id), T);
        }
    }
    let now = T + QUIET_MS;
    h.tick(now);
    h.drain_until(now, |h| h.transport.fetching().0 == 2);
    h.run_for(now, 3);
    let first: Vec<String> = h
        .transport
        .fetches()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(first.len(), 2, "{first:?}");
    assert!(first.contains(&"$0a".to_string()) && first.contains(&"$1a".to_string()));
    for i in 0..rooms.len() {
        for part in ["a", "b"] {
            let id = format!("${i}{part}");
            h.transport.put_file(&id, FakeFile::Bytes(png()));
        }
    }
    h.drain_until(now, |h| h.agent.sends().len() == rooms.len());
    assert!(sent(&h).iter().all(|(_, files)| *files == 2));
    assert_eq!(h.transport.fetching(), (0, 2), "never more than two");
}

#[test]
fn a_reply_to_a_picture_brings_it_again() {
    let (mut h, _, room) = with_chat();
    h.transport.put_file("$a", FakeFile::Bytes(png()));
    h.push(picture(&room, "look", "$a"), T);
    h.tick(T + QUIET_MS);
    h.drain_until(T + QUIET_MS, |h| !h.agent.sends().is_empty());
    let reply = |body: &str, to: &str| {
        let TransportEvent::Message(mut m) = text(&room, body) else {
            unreachable!()
        };
        m.reply_to = Some(to.into());
        TransportEvent::Message(m)
    };
    let now = T + 10_000;
    h.push(reply("the left one", "$a"), now);
    h.drain_until(now, |h| h.agent.sends().len() == 2);
    assert_eq!(sent(&h)[1], ("the left one".to_string(), 1));
    // a message that is no picture, or one from before the server started
    h.push(reply("and this", "$old"), now + 1);
    assert_eq!(sent(&h)[2], ("and this".to_string(), 0));
}

/// One picture is one message of its user's minute, and so is an album.
#[test]
fn an_album_counts_as_one_message() {
    let (mut h, _, room) = with_chat();
    let per_minute = super::super::policy::USER_TURNS_PER_MINUTE;
    for i in 1..per_minute {
        h.push(text(&room, &format!("m{i}")), T);
    }
    for id in ["$a", "$b"] {
        h.transport.put_file(id, FakeFile::Bytes(png()));
        h.push(picture(&room, "", id), T);
    }
    h.tick(T + QUIET_MS);
    h.drain_until(T + QUIET_MS, |h| h.agent.sends().len() == per_minute);
    h.transport.put_file("$c", FakeFile::Bytes(png()));
    h.push(picture(&room, "", "$c"), T + QUIET_MS);
    h.tick(T + 2 * QUIET_MS);
    assert_eq!(
        lines(&h, &room),
        ["Too many messages; wait a minute."],
        "and the next one is too many"
    );
    assert_eq!(h.transport.fetches().len(), 2);
}

/// Neither what was said nor what is in the file is in a log or in what the threads hand on.
#[test]
fn no_log_and_no_event_has_the_caption_or_the_bytes() {
    let lines = crate::git::log_tests::logged(|| {
        let (mut h, _, room) = with_chat();
        for (i, file) in [
            FakeFile::Bytes(png()),
            FakeFile::Bytes(MARKER.into()),
            FakeFile::Fails(TransportErrorKind::Rejected),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("${MARKER}{i}");
            let now = T + 10_000 * i as u64;
            h.transport.put_file(&id, file);
            h.push(picture(&room, MARKER, &id), now);
            h.tick(now + QUIET_MS);
            let (said, sent) = (self::lines(&h, &room).len(), h.agent.sends().len());
            h.drain_until(now + QUIET_MS, |h| {
                self::lines(h, &room).len() + h.agent.sends().len() > said + sent
                    || !h.engine.has_live_state()
            });
        }
        assert_eq!(h.agent.sends().len(), 1);
        assert!(!self::lines(&h, &room).join("\n").contains(MARKER));
    });
    let text = serde_json::json!(lines).to_string();
    for told in ["a file came, ", "(type)", "(rejected)"] {
        assert!(text.contains(told), "{told}: {text}");
    }
    assert!(!text.contains(MARKER), "{text}");
    let file = crate::agent::files::NewFile {
        name: MARKER.into(),
        bytes: png(),
    };
    let event = AgentNotification::FileFetched {
        batch: 1,
        file: Ok(file),
    };
    assert!(!format!("{event:?}").contains(MARKER));
}
