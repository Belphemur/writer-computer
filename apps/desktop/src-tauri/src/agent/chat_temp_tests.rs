//! A chat's temp folder (ADR 2026-12-17) over the fake `claude`: made before the first launch and
//! handed to it (`--add-dir`, the Writer block), kept across every restart of the chat's process,
//! gone with every end of the chat.

use super::*;

/// The chat started the way the app starts it: with a launcher folder under a real app data folder.
fn start_in_app(h: &Harness, chat: &str, label: &str) -> PathBuf {
    let mut p = h.params(chat, label, None);
    p.cli_dir = Some(h.cli_dir());
    h.sessions.start(p).unwrap();
    h.sessions
        .get(label, chat)
        .unwrap()
        .temp_root()
        .unwrap()
        .path()
        .to_path_buf()
}

/// Every launch's argv, whole (the system block spans lines).
fn argvs(h: &Harness) -> Vec<String> {
    h.log("argv.log")
        .split("-p --input-format")
        .skip(1)
        .map(String::from)
        .collect()
}

fn ended(e: &AgentEvent) -> bool {
    matches!(e, AgentEvent::SessionEnded { .. })
}

#[test]
fn the_folder_is_made_before_the_launch_names_it_and_survives_every_restart_of_the_process() {
    let mut h = Harness::new(&["ok-turn", "ok-turn", "ok-turn"], "normal");
    // the port that renders the Writer block as a chat gets it
    h.sessions.ports().set_project(Arc::new(BlockPort));
    let temp = start_in_app(&h, CHAT, "w");
    assert!(temp.is_dir());
    // under this start's folder of the app data, with a name that is not the chat's
    assert!(temp.starts_with(h.fdir.join("app-data").canonicalize().unwrap()));
    assert!(!temp.to_string_lossy().contains(CHAT));
    h.send(CHAT, "x");
    h.turn_finished(CHAT);
    let argv = argvs(&h);
    let add_dir = format!("--add-dir {}", temp.display());
    assert!(argv[0].contains(&add_dir), "{}", argv[0]);
    // its file tools are allowed there with no question (the backend's own rules, K4)
    let rules = super::super::claude_adapter::ClaudeAdapter::temp_rules(
        &crate::pysandbox::chat_tmp::TempRoot::adopt(&temp).unwrap(),
    );
    assert_eq!(rules.len(), 2);
    for rule in rules {
        assert!(argv[0].contains(&rule), "{rule}: {}", argv[0]);
    }
    // the Writer block says where it is, in the one sentence
    assert!(
        argv[0].contains(&format!("This chat's temp folder is `{}`", temp.display())),
        "{}",
        argv[0]
    );
    assert!(argv[0].contains(crate::pysandbox::chat_tmp::SENTENCE));
    std::fs::write(temp.join("kept.txt"), "kept").unwrap();

    // a reload: a new process, the same folder and what is in it
    assert_eq!(
        h.sessions.reload("w", CHAT).unwrap(),
        ReloadOutcome::Started
    );
    h.wait_until("reloaded", || h.lines("pids.log").len() == 2);
    assert!(argvs(&h)[1].contains(&add_dir));
    assert!(temp.join("kept.txt").exists());

    // the idle limit ends the process; the next message starts one again on the same folder
    h.wait_until("idle", || {
        h.sessions.get("w", CHAT).unwrap().idle_since().is_some()
    });
    assert!(h
        .sessions
        .get("w", CHAT)
        .unwrap()
        .end_if_idle(Duration::ZERO)
        .is_some());
    h.wait_until("process ended", || {
        !h.sessions.get("w", CHAT).unwrap().is_live()
    });
    assert!(
        temp.join("kept.txt").exists(),
        "an idle end keeps the folder"
    );
    h.send(CHAT, "again");
    h.turn_finished(CHAT);
    let argv = argvs(&h);
    assert_eq!(argv.len(), 3);
    assert!(argv[2].contains(&add_dir), "{}", argv[2]);
    // a start of the open chat (the pane again) hands the same folder
    let again = start_in_app(&h, CHAT, "w");
    assert_eq!(again, temp);
    assert!(temp.join("kept.txt").exists());
}

#[test]
fn closing_the_chat_deletes_its_folder_and_a_reopened_chat_gets_a_new_empty_one() {
    let mut h = Harness::new(&["ok-turn", "ok-turn"], "normal");
    let temp = start_in_app(&h, CHAT, "w");
    h.send(CHAT, "x");
    h.turn_finished(CHAT);
    std::fs::write(temp.join("a"), "a").unwrap();
    // held, as a run in flight holds its chat: the end deletes the folder, not the last drop
    let held = h.sessions.get("w", CHAT).unwrap();
    h.sessions.close("w", CHAT).unwrap();
    h.next(CHAT, "session-ended", ended);
    h.wait_until("folder gone", || !temp.exists());
    drop(held);
    let reopened = start_in_app(&h, CHAT, "w");
    assert_ne!(reopened, temp);
    assert_eq!(std::fs::read_dir(&reopened).unwrap().count(), 0);
}

#[test]
fn a_window_close_a_vault_switch_the_feature_off_and_quitting_delete_the_folders() {
    let mut h = Harness::new(&["ok-turn"; 4], "normal");
    let other = "7b3a52b3-0c8d-4e63-9d47-3a2d5ff1b222";
    let mine = start_in_app(&h, CHAT, "w");
    let theirs = start_in_app(&h, other, "w2");
    assert_ne!(mine, theirs);
    h.send(CHAT, "x");
    h.turn_finished(CHAT);
    // the window closes (or leaves its vault): its chats' folders go at once, not the other's
    h.sessions.kill_window("w");
    // (from the close step on nothing is inside it; its files go off the calling thread)
    h.wait_until("mine gone", || !mine.exists());
    assert!(theirs.exists());
    h.next(CHAT, "session-ended", ended);
    // the feature is switched off, or the app quits (`kill_all`): every folder goes
    let third = "8c4b63c4-1d9e-4f74-8e58-4b3e6aa2c333";
    let more = start_in_app(&h, third, "w");
    h.sessions.stop();
    h.wait_until("all gone", || !theirs.exists() && !more.exists());
}

#[test]
fn a_chat_that_ended_hands_no_folder_and_dropping_the_session_deletes_it() {
    let h = Harness::new(&["ok-turn"], "normal");
    let temp = start_in_app(&h, CHAT, "w");
    let session = h.sessions.get("w", CHAT).unwrap();
    let root = session.temp_root().unwrap();
    assert!(root.intact());
    session.shutdown();
    // the gates close with the call itself; the files are removed off its thread
    assert!(root.ended() && !root.intact() && !root.holds(&temp.join("x")));
    h.wait_until("gone", || !temp.exists());
    assert!(
        session.temp_root().is_none(),
        "an ended chat hands no folder"
    );
    // a shutdown after a close that never saw its process exit still deletes (quitting at once)
    let other = "7b3a52b3-0c8d-4e63-9d47-3a2d5ff1b222";
    let temp = start_in_app(&h, other, "w");
    let s = h.sessions.get("w", other).unwrap();
    s.close();
    s.shutdown();
    h.wait_until("gone", || !temp.exists());
}

#[test]
fn a_chat_with_no_app_data_has_no_folder_and_its_launch_names_none() {
    let mut h = Harness::new(&["ok-turn"], "normal");
    h.start(CHAT);
    assert!(h.sessions.get("w", CHAT).unwrap().temp_root().is_none());
    h.send(CHAT, "x");
    h.turn_finished(CHAT);
    let argv = &argvs(&h)[0];
    assert!(
        !argv.contains("--add-dir")
            && !argv.contains("temp folder is")
            && !argv.contains("--allowedTools"),
        "{argv}"
    );
}
