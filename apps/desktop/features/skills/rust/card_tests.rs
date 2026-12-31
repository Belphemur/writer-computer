//! What each review looks like as a card that no code of this feature draws. The answers are given
//! on a real host in `serve/agent_host_tests.rs`.

use super::super::run_allow::Origin;
use super::super::secrets::fake::Recording;
use super::super::trust::RunCard;
use super::*;
use crate::agent::cards::HIDDEN_TEXT;
use std::path::Path;

fn preview(kind: &str) -> Preview {
    Preview {
        kind: kind.into(),
        tool: format!("skill_{kind}"),
        name: "tidy".into(),
        place: "vault".into(),
        folder: ".agents/skills/tidy".into(),
        files: vec![ReviewFile::whole("SKILL.md", "Tidy.", FileChange::New)],
        secrets: vec![],
        folders: vec![],
        info: vec![],
        hints: vec![],
        args: vec![],
        reads: vec![],
        online: false,
        was_online: false,
        online_blocked: None,
        user_written: false,
        run: None,
        writes_data: false,
        script: None,
        timeout_secs: None,
        was_timeout_secs: None,
    }
}

fn run(secrets: &[&str], only: Option<Origin>) -> Preview {
    let names: Vec<String> = secrets.iter().map(|s| s.to_string()).collect();
    let reason = if names.is_empty() {
        CardReason::Unapproved
    } else {
        CardReason::Secrets {
            names: names.clone(),
        }
    };
    Preview {
        secrets: names,
        run: Some(RunCard {
            only,
            ..RunCard::new(reason, Some("hash"))
        }),
        ..preview("run")
    }
}

fn folder(mode: crate::pysandbox::grants::Mode) -> crate::pysandbox::grants::Folder {
    crate::pysandbox::grants::Folder {
        folder: "/home/me/data".into(),
        declared: None,
        mode,
        write_pending: false,
        sockets: false,
        has_socket: false,
        hidden: vec![],
        login_tokens: vec![],
    }
}

fn offers(p: &Preview) -> Vec<(CardChoice, String)> {
    view(p, Vec::new())
        .offers
        .into_iter()
        .map(|o| (o.choice, o.label))
        .collect()
}

fn all_text(v: &CardView) -> String {
    v.blocks
        .iter()
        .map(|b| match b {
            CardBlock::Text { text }
            | CardBlock::AgentSays { text }
            | CardBlock::Code { text, .. } => text.as_str(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn each_review_offers_what_its_pane_card_does() {
    use crate::pysandbox::grants::Mode;
    use CardChoice::{Always, ForChat, No, Yes, YesStricter};
    let online = Preview {
        online: true,
        ..preview("update")
    };
    let writes = Preview {
        folders: vec![folder(Mode::ReadWrite)],
        ..run(&["KEY"], None)
    };
    let keep = |only| Preview {
        kind: "keep".into(),
        ..run(&["KEY"], Some(only))
    };
    for (what, p, choices) in [
        ("create", preview("create"), vec![Yes, No]),
        ("online update", online, vec![Yes, YesStricter, No]),
        ("run with no secret", run(&[], None), vec![Yes, No]),
        (
            "run with a secret",
            run(&["KEY"], None),
            vec![Yes, ForChat, Always, No],
        ),
        (
            "run that writes a folder",
            writes,
            vec![Yes, YesStricter, ForChat, Always, No],
        ),
        (
            "keep, approved in the chat",
            keep(Origin::Chat),
            vec![Yes, ForChat, No],
        ),
        (
            "keep, approved in the project",
            keep(Origin::Project),
            vec![Yes, Always, No],
        ),
    ] {
        let got: Vec<_> = offers(&p).into_iter().map(|(c, _)| c).collect();
        assert_eq!(got, choices, "{what}");
    }
    // approving a skill with no secret is what trusts it: it is not "once"
    assert_eq!(offers(&run(&[], None))[0].1, "approve");
    assert_eq!(offers(&run(&["KEY"], None))[0].1, "allow once");
}

#[test]
fn everything_the_call_would_write_or_run_is_shown() {
    let p = Preview {
        args: vec!["--in".into(), "a b".into()],
        reads: vec!["Notes/A.md".into()],
        hints: vec!["It has no script".into()],
        timeout_secs: Some(600),
        writes_data: true,
        script: Some("print('made')".into()),
        user_written: true,
        files: vec![
            ReviewFile::whole("SKILL.md", "Tidy.", FileChange::New),
            ReviewFile::whole("scripts/run.py", "print(1)\u{202e}", FileChange::New),
        ],
        ..run(&["KEY"], None)
    };
    let v = view(&p, vec!["KEY".into()]).marked();
    assert_eq!(v.title, "Run of skill tidy");
    assert_eq!(v.wants, ["KEY"]);
    let shown = all_text(&v);
    for part in [
        "\"a b\"",
        "Notes/A.md",
        "It has no script",
        "Runs up to",
        core::data_writes_line(),
        "print('made')",
        "You wrote this skill",
        "Tidy.",
        "print(1)⟨U+202E⟩",
        HIDDEN_TEXT,
        "Not stored yet: KEY",
        crate::agent::cards::ENTER_ON_DESKTOP,
    ] {
        assert!(shown.contains(part), "{part} is not in {shown}");
    }
}

#[test]
fn a_card_names_the_secrets_its_project_does_not_have() {
    let reviews = Reviews::default();
    let secrets = Recording::default();
    let v = Path::new("/v");
    let submit = || {
        reviews.submit(
            v,
            "chat",
            "aaaa1111",
            run(&["OLD", "NEW"], None),
            None,
            Instant::now(),
        )
    };
    let id = submit();
    secrets.stored.lock().unwrap().push("OLD".into());
    let ask = |chat: &str, id: &str| CardQuery {
        root: v.into(),
        chat_id: chat.into(),
        card_id: id.into(),
        command: "skill_run".into(),
    };
    let shown = look(&reviews, &secrets, Some(v), &ask("chat", &id));
    let Some(CardLook::Open(view)) = shown else {
        panic!("the card is open")
    };
    assert_eq!(view.wants, ["NEW"]);
    // another chat's card is not shown to it
    assert!(look(&reviews, &secrets, Some(v), &ask("other", &id)).is_none());
    reviews.close_chat(v, "chat");
    assert!(matches!(
        look(&reviews, &secrets, Some(v), &ask("chat", &id)),
        Some(CardLook::Ended(CardEnd::Gone))
    ));
}
