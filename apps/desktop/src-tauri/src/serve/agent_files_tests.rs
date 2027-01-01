//! Pictures and PDFs in a chat the host runs (ADR 2026-12-31): what the agent is sent, what the note
//! keeps, and what a refused message leaves behind (nothing). The agent is the fake `claude`.

use super::agent_host_tests::{agent_host, send_to, AgentHost};
use super::feature_tests::wait_for;
use super::SERVE_LABEL;
use crate::agent::backend::AgentModel;
use crate::agent::events::ContextRef;
use crate::agent::files::{FileKind, FileRefused, NewFile};
use crate::agent::host_chats::{HostChat, HostMessage, SendRefused};
use crate::agent::session::{PaneMessage, Way};
use crate::agent::{chat_store, model_cache};
use base64::Engine as _;
use serde_json::{json, Value};

/// In the name and in the bytes of the files here: no log may have it.
const MARKER: &str = "zqMARKERqz";
pub(crate) const ASSETS: &str = ".writer/chats/assets";

/// A picture too small to be looked into: it goes as it is.
fn picture() -> Vec<u8> {
    [b"\x89PNG\r\n\x1a\n", MARKER.as_bytes()].concat()
}

fn pdf() -> Vec<u8> {
    [b"%PDF-1.7\n", MARKER.as_bytes()].concat()
}

fn file(name: &str, bytes: Vec<u8>) -> NewFile {
    let name = name.into();
    NewFile { name, bytes }
}

fn with_files(text: &str, files: Vec<NewFile>) -> HostMessage {
    HostMessage {
        files,
        ..HostMessage::text(text)
    }
}

fn model(id: &str, reads: Option<bool>) -> AgentModel {
    AgentModel {
        id: id.into(),
        resolves_to: None,
        label: id.into(),
        description: None,
        supports_effort: false,
        effort_levels: Vec::new(),
        images: reads,
        pdfs: reads,
    }
}

/// Two models are known: one that reads no file, one that does not say.
pub(super) fn know_models(h: &AgentHost) {
    let models = [model("words", Some(false)), model("quiet", None)];
    model_cache::write(&h.served.data, "claude", &models).unwrap();
}

/// The content of every user message the agent got, in order.
pub(crate) fn received(h: &AgentHost) -> Vec<Value> {
    let log = std::fs::read_to_string(&h.log).unwrap_or_default();
    log.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["ev"] == "stdin" && v["type"] == "user")
        .map(|v| v["content"].clone())
        .collect()
}

pub(crate) fn block(kind: &str, media_type: &str, bytes: &[u8]) -> Value {
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    json!({"type": kind, "source": {"type": "base64", "media_type": media_type, "data": data}})
}

pub(crate) fn has_block(content: &Value, block: &Value) -> bool {
    content.as_array().is_some_and(|a| a.contains(block))
}

pub(super) fn text_of(content: &Value) -> &str {
    let parts = content.as_array().unwrap();
    let text = parts.iter().find(|p| p["type"] == "text").unwrap();
    text["text"].as_str().unwrap()
}

pub(crate) fn assets(h: &AgentHost) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(h.served.root.join(ASSETS)) else {
        return Vec::new();
    };
    let names = dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

fn refused(h: &AgentHost, chat: &HostChat, message: HostMessage) -> SendRefused {
    send_to(&h.chats(), chat, None, message).unwrap_err()
}

/// The first message of a chat, one it is idle for and one that waits for a turn each bring their
/// file, natively and with a line that names it; the note has what was typed and an embed.
#[test]
fn a_picture_reaches_the_agent_first_idle_and_queued() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let image = block("image", "image/png", &picture());
    h.send_message(
        &chat,
        with_files("look at this", vec![file("a.png", picture())]),
    );
    h.written(&chat, "FAKE-CLAUDE-REPLY: look at this");
    wait_for("idle", || !h.chats().turn(&chat.chat_id).running);
    let first = received(&h).remove(0);
    assert!(has_block(&first, &image), "{first}");
    assert_eq!(text_of(&first).matches("<references>").count(), 1);
    assert!(text_of(&first).contains(&format!("- @{ASSETS}/a.png (image")));

    // the words can be few: a PDF with none
    h.send_message(&chat, with_files("", vec![file("paper.pdf", pdf())]));
    wait_for("the PDF arrives", || received(&h).len() == 2);
    let second = received(&h).remove(1);
    let document = block("document", "application/pdf", &pdf());
    assert!(has_block(&second, &document), "{second}");
    wait_for("idle", || !h.chats().turn(&chat.chat_id).running);

    let said = h.send(&chat, "[fake:slow] think");
    wait_for("the turn runs", || said.lock().contains("think"));
    assert!(h.chats().turn(&chat.chat_id).running);
    h.send_message(
        &chat,
        with_files("and this", vec![file("a.png", picture())]),
    );
    let note = h.written(&chat, "FAKE-CLAUDE-REPLY: and this");
    let last = received(&h).pop().unwrap();
    assert!(has_block(&last, &image), "{last}");
    for path in ["a.png", "paper.pdf", "a 1.png"] {
        let embed = format!("![[{ASSETS}/{path}]]");
        assert_eq!(note.matches(&embed).count(), 1, "{embed} in {note}");
    }
    assert!(note.contains(&format!("![[{ASSETS}/a.png]]\n\nlook at this")));
    let turns = chat_store::parse_note(&note).unwrap().1.turns;
    let users = turns.iter().filter(|t| t.role == chat_store::Role::User);
    assert_eq!(users.count(), 4, "{note}");
    let kept = std::fs::read(h.served.root.join(ASSETS).join("a.png")).unwrap();
    assert_eq!(kept, picture());
}

/// A pane's message: its own prompt with the note it names, a file of the vault it names, and one it
/// brings. The note keeps the words that were typed; the prompt has one list, each line once.
#[test]
fn a_panes_prompt_keeps_its_references_and_gets_the_new_files_line() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    std::fs::write(h.served.root.join("map.png"), picture()).unwrap();
    let header = "Attached by the user, paths relative to the working directory (read them with the Read tool when relevant):";
    let map = "- @map.png (image, also attached to this message)";
    let prompt = format!(
        "compare @Words.md\n\n<references>\n{header}\n- @Words.md (note)\n{map}\n</references>"
    );
    let path = |p: &str| p.to_string();
    h.send_message(
        &chat,
        HostMessage {
            prompt: Some(prompt),
            context: vec![
                ContextRef::Note {
                    path: path("Words.md"),
                },
                ContextRef::Image {
                    path: path("map.png"),
                },
            ],
            ..with_files("compare [[Words]]", vec![file("b.png", picture())])
        },
    );
    h.written(&chat, "FAKE-CLAUDE-REPLY: compare");
    let got = received(&h).remove(0);
    let text = text_of(&got);
    assert_eq!(text.matches("<references>").count(), 1, "{text}");
    for line in [
        "- @Words.md (note)".to_string(),
        map.to_string(),
        format!("- @{ASSETS}/b.png (image, also attached to this message)"),
    ] {
        assert_eq!(text.lines().filter(|l| **l == line).count(), 1, "{text}");
    }
    let note = h.note(&chat);
    let user = note.split("## assistant").next().unwrap();
    assert!(user.contains("compare [[Words]]"), "{user}");
    assert!(!user.contains("<references>"), "{user}");
    // it was in the vault already: named where it is, never copied
    assert!(user.contains("![[map.png]]"), "{user}");
    assert_eq!(assets(&h), ["b.png"]);
}

/// A chat of a project keeps its files in the project's own folder and names them from there.
#[test]
fn a_projects_chat_keeps_its_files_in_the_project() {
    let Some(h) = agent_host() else { return };
    std::fs::create_dir_all(h.served.root.join("Projects/Demo")).unwrap();
    let chat = HostChat {
        project_path: Some("Projects/Demo".into()),
        ..h.chat()
    };
    h.send_message(&chat, with_files("look", vec![file("a.png", picture())]));
    wait_for("it arrives", || !received(&h).is_empty());
    let got = received(&h).remove(0);
    let line = "- @.chats/assets/a.png (image, also attached to this message)";
    assert!(text_of(&got).contains(line), "{got}");
    let saved = h.served.root.join("Projects/Demo/.chats/assets/a.png");
    assert_eq!(std::fs::read(saved).unwrap(), picture());
}

/// A refused message writes nothing, keeps no file and starts no program, and says why as a type.
#[test]
fn a_model_that_reads_no_picture_refuses_the_whole_message_and_nothing_is_left() {
    let Some(h) = agent_host() else { return };
    know_models(&h);
    let chat = HostChat {
        model: Some("words".into()),
        ..h.chat()
    };
    let before = h.note(&chat);
    let with_picture = || with_files("look", vec![file("a.png", picture())]);
    let cannot = |kind| FileRefused::CannotRead {
        model: "words".into(),
        kind,
    };
    let why = refused(&h, &chat, with_picture());
    assert_eq!(why, SendRefused::File(cannot(FileKind::Image)));
    assert_eq!(why.to_string(), "words cannot read images");
    // a door can ask before it fetches anything
    let asked = |kind| h.chats().takes_files(&chat, &[kind]);
    assert_eq!(asked(FileKind::Document), Err(cannot(FileKind::Document)));
    for (bytes, why) in [
        (b"\0\0\0\x18ftypheic".to_vec(), FileRefused::Heic),
        (b"plain words".to_vec(), FileRefused::Unsupported),
    ] {
        let message = with_files("look", vec![file("x.png", bytes)]);
        assert_eq!(refused(&h, &chat, message), SendRefused::File(why));
    }
    let limit = crate::agent::files::limits().max_files;
    let many = with_files("look", vec![file("a.png", picture()); limit + 1]);
    let quiet = HostChat {
        model: Some("quiet".into()),
        ..chat.clone()
    };
    assert_eq!(
        refused(&h, &quiet, many),
        SendRefused::File(FileRefused::TooMany { limit })
    );
    assert_eq!(h.note(&chat), before);
    assert_eq!(assets(&h), [""; 0]);
    assert!(received(&h).is_empty() && !h.log.exists(), "nothing ran");

    // words alone go, and a model that does not say gets the picture
    h.send_message(&chat, HostMessage::text("just words"));
    h.written(&chat, "FAKE-CLAUDE-REPLY: just words");
    let other = HostChat {
        model: Some("quiet".into()),
        ..h.chat()
    };
    h.send_message(&other, with_picture());
    h.written(&other, "FAKE-CLAUDE-REPLY: look");

    // the running chat's model is asked the same, and by the desktop's own send too
    let why = refused(&h, &chat, with_picture());
    assert_eq!(why, SendRefused::File(cannot(FileKind::Image)));
    std::fs::write(h.served.root.join("map.png"), picture()).unwrap();
    let map = [FileKind::Image.context_ref("map.png".into())];
    let id = uuid::Uuid::new_v4().to_string();
    let sessions = std::sync::Arc::clone(h.chats().sessions());
    let sent = sessions.send(SERVE_LABEL, &chat.chat_id, &id, "look".into(), &map);
    assert_eq!(sent.unwrap_err().0, "words cannot read images");
    assert_eq!(received(&h).len(), 2, "neither reached the agent");

    // one that was taken before it waited for a turn goes; only the model is not asked again
    let accepted = |context: &[ContextRef]| {
        let id = uuid::Uuid::new_v4().to_string();
        let message = PaneMessage {
            accepted: true,
            ..PaneMessage::new(&id, "look".into(), context)
        };
        sessions.deliver(SERVE_LABEL, &chat.chat_id, message, Way::Send)
    };
    let many: Vec<_> = (0..=limit)
        .map(|i| FileKind::Image.context_ref(format!("{i}.png")))
        .collect();
    let why = accepted(&many).unwrap_err().0;
    assert_eq!(why, FileRefused::TooMany { limit }.to_string());
    accepted(&map).unwrap();
    wait_for("the accepted one goes", || received(&h).len() == 3);
    let last = received(&h).pop().unwrap();
    assert!(
        has_block(&last, &block("image", "image/png", &picture())),
        "{last}"
    );
    wait_for("idle", || !h.chats().turn(&chat.chat_id).running);

    // the way out the refusal leaves: another model for the same running chat
    let switched = HostChat {
        model: Some("quiet".into()),
        ..chat
    };
    h.chats().set_model(&switched).unwrap();
    h.send_message(&switched, with_picture());
    wait_for("the picture goes", || received(&h).len() == 4);
    let last = received(&h).pop().unwrap();
    assert!(
        has_block(&last, &block("image", "image/png", &picture())),
        "{last}"
    );
}

/// A message that got no place (the chat was ended under it) leaves no file; one the note has keeps
/// its file, sent or not.
#[test]
fn a_file_stays_only_with_a_message_the_note_has() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let mut wrong = with_files("look", vec![file("a.png", picture())]);
    wrong.id = "no id".into();
    assert!(matches!(refused(&h, &chat, wrong), SendRefused::Invalid(_)));
    let mut outside = with_files("look", vec![file("a.png", picture())]);
    outside.context = vec![FileKind::Image.context_ref("../x.png".into())];
    let outside = refused(&h, &chat, outside);
    assert!(matches!(outside, SendRefused::Invalid(_)), "{outside}");
    assert_eq!(assets(&h), [""; 0]);

    let weak = std::sync::Arc::downgrade(&chats);
    chats.set_start_hook(Some(std::sync::Arc::new(move || {
        weak.upgrade().unwrap().close_vault(SERVE_LABEL);
    })));
    let late = with_files("too late", vec![file("a.png", picture())]);
    assert_eq!(refused(&h, &chat, late), SendRefused::Ended);
    chats.set_start_hook(None);
    let note = h.note(&chat);
    assert!(
        note.contains("too late") && note.contains("a.png"),
        "{note}"
    );
    assert_eq!(assets(&h), ["a.png"]);
}

/// A send that ends after its files were saved and before the note names them takes them back: the
/// chat closed under it, or its note is not there.
#[test]
fn a_message_with_no_place_takes_its_saved_files_back() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let before = h.note(&chat);
    let weak = std::sync::Arc::downgrade(&chats);
    let folder = h.served.root.join(ASSETS);
    let saved = folder.join("a.png");
    chats.set_ready_hook(Some(std::sync::Arc::new(move || {
        assert!(saved.is_file(), "the file is there by now");
        weak.upgrade().unwrap().close_vault(SERVE_LABEL);
    })));
    let look = |text: &str| with_files(text, vec![file("a.png", picture())]);
    assert_eq!(refused(&h, &chat, look("closed")), SendRefused::Ended);
    chats.set_ready_hook(None);
    assert_eq!(h.note(&chat), before);
    assert_eq!(assets(&h), [""; 0]);
    assert!(!h.log.exists(), "nothing ran");

    // a chat whose note is not there: nothing names the file, and nothing took the message
    let lost = HostChat {
        chat_id: uuid::Uuid::new_v4().to_string(),
        ..chat.clone()
    };
    let weak = std::sync::Arc::downgrade(&chats);
    chats.set_start_hook(Some(std::sync::Arc::new(move || {
        weak.upgrade().unwrap().close_vault(SERVE_LABEL);
    })));
    refused(&h, &lost, look("no note"));
    chats.set_start_hook(None);
    assert_eq!(assets(&h), [""; 0]);
}

/// The same for one that would wait for the running turn of a chat that is being handed over.
#[test]
fn a_message_of_a_chat_being_handed_over_takes_its_saved_files_back() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let said = h.send(&chat, "[fake:slow] think");
    wait_for("the turn runs", || said.lock().contains("think"));
    let held = std::sync::Arc::new(parking_lot::Mutex::new(None));
    let (weak, guard, id) = (
        std::sync::Arc::downgrade(&chats),
        std::sync::Arc::clone(&held),
        chat.chat_id.clone(),
    );
    chats.set_queue_hook(Some(std::sync::Arc::new(move || {
        *guard.lock() = weak.upgrade().unwrap().sessions().begin_handoff(&id);
    })));
    let message = with_files("handed over", vec![file("a.png", picture())]);
    let why = refused(&h, &chat, message);
    assert!(matches!(why, SendRefused::Failed(_)), "{why}");
    assert!(held.lock().take().is_some(), "the handoff was under way");
    chats.set_queue_hook(None);
    chats.flush(&chat.chat_id).unwrap();
    let note = h.note(&chat);
    assert!(
        !note.contains("handed over") && !note.contains("a.png"),
        "{note}"
    );
    assert_eq!(assets(&h), [""; 0]);
}

/// A caller that lost its answer sends the same id again: the first answer, and nothing twice. A
/// refusal is an answer; another chat's message is another message.
#[test]
fn a_repeated_message_id_answers_the_first_result_and_sends_nothing() {
    let Some(h) = agent_host() else { return };
    know_models(&h);
    let (chat, chats) = (h.chat(), h.chats());
    let id = uuid::Uuid::new_v4().to_string();
    let message = |id: &str| HostMessage {
        id: id.into(),
        ..with_files("look", vec![file("a.png", picture())])
    };
    // two at once: the second waits for the first
    std::thread::scope(|s| {
        let sends = [(); 2].map(|()| s.spawn(|| send_to(&chats, &chat, None, message(&id))));
        for sent in sends {
            assert_eq!(sent.join().unwrap(), Ok(()));
        }
    });
    h.written(&chat, "FAKE-CLAUDE-REPLY: look");
    wait_for("idle", || !chats.turn(&chat.chat_id).running);
    let again = message(&id.to_uppercase());
    assert_eq!(send_to(&chats, &chat, None, again), Ok(()));
    chats.flush(&chat.chat_id).unwrap();
    let note = h.note(&chat);
    let turns = chat_store::parse_note(&note).unwrap().1.turns;
    let users = turns.iter().filter(|t| t.role == chat_store::Role::User);
    assert_eq!(users.count(), 1, "{note}");
    assert_eq!(assets(&h), ["a.png"]);
    assert_eq!(received(&h).len(), 1);

    let blind = HostChat {
        model: Some("words".into()),
        ..h.chat()
    };
    let why = refused(&h, &blind, message(&id));
    assert!(matches!(why, SendRefused::File(_)), "{why}");
    let sighted = HostChat {
        model: Some("quiet".into()),
        ..blind
    };
    assert_eq!(refused(&h, &sighted, message(&id)), why, "the first answer");
    h.send_message(&sighted, message(&uuid::Uuid::new_v4().to_string()));
    h.written(&sighted, "FAKE-CLAUDE-REPLY: look");
}

/// Nothing of a file is in a log: no byte, no name, in a message that goes and in one that does not.
#[test]
fn no_log_has_the_name_or_the_bytes_of_a_file() {
    let Some(h) = agent_host() else { return };
    know_models(&h);
    let named = || vec![file(&format!("{MARKER}.png"), picture())];
    let chat = |model: &str| HostChat {
        model: Some(model.into()),
        ..h.chat()
    };
    let (words, quiet) = (chat("words"), chat("quiet"));
    let lines = crate::git::log_tests::logged(|| {
        refused(&h, &words, with_files("look", named()));
        let gone = [FileKind::Image.context_ref(format!("{MARKER}/gone.png"))];
        let message = HostMessage {
            context: gone.to_vec(),
            ..HostMessage::text("look")
        };
        refused(&h, &quiet, message);
        h.send_message(&quiet, with_files("look", named()));
        h.written(&quiet, "FAKE-CLAUDE-REPLY: look");
    });
    let text = json!(lines).to_string();
    let told = text.matches("a message with files was refused").count();
    assert_eq!(told, 2, "{text}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(picture());
    assert!(!text.contains(MARKER) && !text.contains(&encoded), "{text}");
}
