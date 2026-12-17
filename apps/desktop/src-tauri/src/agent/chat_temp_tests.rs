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
    // the agent's own access to it asks as anywhere outside the vault (ADR 2026-12-17, the split):
    // no added folder, no allow rule (K4), no word of it in the Writer block
    let no_trace = |argv: &str| {
        let dir = temp.to_string_lossy();
        assert!(!argv.contains("--add-dir "), "{argv}");
        assert!(!argv.contains(&*dir), "{argv}");
        assert!(
            !argv.contains("--allowedTools Read(/") && !argv.contains("Edit(//"),
            "{argv}"
        );
        assert!(
            !argv.contains(crate::pysandbox::chat_tmp::SENTENCE),
            "{argv}"
        );
    };
    no_trace(&argv[0]);
    // the session still keeps it for the chat's runs
    assert!(h.sessions.get("w", CHAT).unwrap().temp_root().is_some());
    std::fs::write(temp.join("kept.txt"), "kept").unwrap();

    // a reload: a new process, the same folder and what is in it
    assert_eq!(
        h.sessions.reload("w", CHAT).unwrap(),
        ReloadOutcome::Started
    );
    h.wait_until("reloaded", || h.lines("pids.log").len() == 2);
    no_trace(&argvs(&h)[1]);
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
    no_trace(&argv[2]);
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

/// The folder's "a run is in flight" is the chat's run lease and nothing else: held from the
/// lease's start to its drop (a late run, a Stop and a dropped call end it by dropping it, after
/// its process really ended), and the last lease of an ended chat clears the folder.
#[test]
fn the_folder_is_in_flight_exactly_as_long_as_a_run_lease_lives() {
    let h = Harness::new(&["ok-turn"], "normal");
    let temp = start_in_app(&h, CHAT, "w");
    let s = h.sessions.get("w", CHAT).unwrap();
    let root = s.temp_root().unwrap();
    assert_eq!(root.runs_in_flight(), 0);
    let (a, b) = (s.begin_run().unwrap(), s.begin_run().unwrap());
    assert_eq!(root.runs_in_flight(), 2);
    // a Stop fires the tokens; the runs (late ones too) still hold the folder until they end
    h.sessions.cancel("w", CHAT).unwrap();
    assert!(a.token.is_cancelled());
    assert_eq!(root.runs_in_flight(), 2);
    drop(a);
    assert_eq!(root.runs_in_flight(), 1);
    // the chat ends with a run still going: the files stay until its last run has ended
    std::fs::write(temp.join("made-by-the-run"), "x").unwrap();
    s.shutdown();
    assert!(root.ended());
    assert!(root.runs_in_flight() == 1 && temp.join("made-by-the-run").exists());
    drop(b);
    assert_eq!(root.runs_in_flight(), 0);
    h.wait_until("gone", || !temp.exists());
}

fn fixture(name: &str) -> serde_json::Value {
    let path = format!("{}/src/agent/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// What the real CLI does with a link in an INTERMEDIATE folder of the temp folder (K5, with and
/// without `Read(//dir/**)` / `Edit(//dir/**)`; K6, with a `PreToolUse` hook that allows every file
/// call). In the mode Writer launches: a Read or a Write through a linked folder, a Read of a linked
/// file and the preliminary Read of an Edit are asked, and what the outside file holds never reaches
/// the model; a Write over a linked file is refused after the Read it needs was asked. The rows of
/// an Edit show only that preliminary Read being asked: the Edit's own link check is NOT exercised
/// by this capture (its Read was denied, so it never ran). A hook's allow ends the CLI's checks for
/// a read but not for a write, and plan mode asks for every write whatever the hook says. Pinned so
/// the static rules (`ClaudeAdapter::temp_rules`) are not read as more than they are.
#[test]
fn the_cli_resolves_a_link_in_an_intermediate_folder_at_each_call() {
    let k5 = fixture("k-k05-chat-temp-intermediate-links.json");
    for launch in ["add-dir", "rules"] {
        for case in [
            "read-through-linked-folder",
            "read-linked-file",
            "write-through-linked-folder",
            "write-linked-file",
            "edit-through-linked-folder",
            "edit-linked-file",
        ] {
            let row = &k5["rows"][format!("{launch}/manual/{case}")];
            let questions = row["questions"].as_array().unwrap();
            assert!(
                !questions.is_empty(),
                "{launch}/{case}: nothing asked: {row}"
            );
            // what was asked: the call itself, or the Read an Edit or an overwrite starts with
            let asked = questions[0].as_str().unwrap();
            let expected = if case.starts_with("edit") || case == "write-linked-file" {
                "Read"
            } else {
                case.split('-')
                    .next()
                    .map(|t| if t == "read" { "Read" } else { "Write" })
                    .unwrap()
            };
            assert_eq!(asked, expected, "{launch}/{case}");
            assert_eq!(row["outside_made"], false, "{launch}/{case}");
            assert_eq!(row["outside_new"], false, "{launch}/{case}");
            assert_eq!(row["outside_text"], "OUTSIDE-TEXT-k4", "{launch}/{case}");
            if case.starts_with("read") {
                assert_eq!(row["outside_reached_model"], false, "{launch}/{case}");
            }
        }
        // an overwrite of a linked file ends in the tool's own refusal text
        let row = &k5["rows"][format!("{launch}/manual/write-linked-file")];
        assert!(
            row["tool_results"].to_string().contains("not been read"),
            "{row}"
        );
    }
    // the rules make a write in the folder card-free; add-dir alone does not
    assert_eq!(k5["rows"]["rules/manual/write-new"]["new_txt"], true);
    assert_eq!(k5["rows"]["add-dir/manual/write-new"]["new_txt"], false);
    let k6 = fixture("k-k06-chat-temp-hook.json");
    let row = |k: &str| &k6["rows"][k];
    // a hook's allow: a read through a link is card-free (the CLI checks nothing more)...
    assert!(row("manual/read-through-linked-folder")["questions"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(row("manual/read-through-linked-folder")["tool_results"]
        .to_string()
        .contains("OUTSIDE-TEXT"));
    // ...a write through one is still asked, and plan mode still asks for any write
    assert_eq!(
        row("manual/write-through-linked-folder")["questions"][0],
        "Write"
    );
    assert_eq!(row("manual/write-new")["new_txt"], true);
    assert_eq!(row("plan/write-new")["questions"][0], "Write");
    assert_eq!(row("plan/write-new")["new_txt"], false);
}
