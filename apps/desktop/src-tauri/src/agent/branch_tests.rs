use super::*;
use crate::index::resolve::PathIndex;
use std::cell::RefCell;
use tempfile::TempDir;

const ID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const LONG: &str = "Goal\nShip the Q4 review.\n\nDecisions\nKeep the client notes tagged #client and review them weekly.\n\nWork done\nRead the notes and wrote the plan.\n\nFiles changed\nPlan.md\n\nOpen items\nSend it to the team.";

/// A saved chat of two exchanges whose first assistant message changed a file.
fn vault() -> (TempDir, std::path::PathBuf) {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    let md = format!(
        "---\nwriter-chat-id: {ID}\nwriter-chat-title: Plan the review\nwriter-chat-model: sonnet\n\
         writer-chat-created: 1794906725123\nwriter-chat-updated: 1794906785123\n---\n\n\
         ## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1}} -->\n\nFirst question.\n\n\
         ## assistant · 2026-11-17 09:13\n<!-- writer:msg {{\"id\":\"m1-a\",\"at\":2,\"reason\":\"completed\"}} -->\n\nFirst answer.\n\n\
         <!-- writer:changes {{\"turnId\":\"t1\",\"files\":[{{\"path\":\"Plan.md\",\"status\":\"modified\",\"added\":3,\"removed\":1}}]}} -->\n\n\
         ## user · 2026-11-17 09:14\n<!-- writer:msg {{\"id\":\"m2\",\"at\":3}} -->\n\nSecond question.\n\n\
         ## assistant · 2026-11-17 09:15\n<!-- writer:msg {{\"id\":\"m2-a\",\"at\":4,\"reason\":\"completed\"}} -->\n\nSecond answer.\n"
    );
    chat_store::save(&root, ID, &md, None).unwrap();
    (d, root)
}

/// A scripted backend: the models it was asked and what each answers.
struct Fake {
    answers: RefCell<Vec<Result<String, TitleFailure>>>,
    asked: RefCell<Vec<(Option<String>, String, String)>>,
    /// The time each call was given, and how long every call takes before it answers.
    timeouts: RefCell<Vec<std::time::Duration>>,
    takes: std::time::Duration,
}

impl Fake {
    fn new(answers: Vec<Result<String, TitleFailure>>) -> Self {
        Self {
            answers: RefCell::new(answers),
            asked: RefCell::new(Vec::new()),
            timeouts: RefCell::new(Vec::new()),
            takes: std::time::Duration::ZERO,
        }
    }
}

impl TitleAsker for Fake {
    fn ask(&self, _: Option<&str>, _: &str, _: &str) -> Result<String, TitleFailure> {
        unreachable!("a branch summary asks for text")
    }
    fn ask_text(
        &self,
        model: Option<&str>,
        system: &str,
        prompt: &str,
        timeout: std::time::Duration,
    ) -> Result<String, TitleFailure> {
        self.timeouts.borrow_mut().push(timeout);
        std::thread::sleep(self.takes);
        self.asked
            .borrow_mut()
            .push((model.map(str::to_string), system.into(), prompt.into()));
        self.answers.borrow_mut().remove(0)
    }
}

fn run(
    fake: &Fake,
    root: &std::path::Path,
    upto: Option<&str>,
) -> Result<BranchSummary, BranchError> {
    summarize(
        Ok(fake as &dyn TitleAsker),
        root,
        ID,
        upto,
        None,
        None,
        Links::default(),
    )
}

#[test]
fn the_agent_writes_the_summary_from_the_whole_note() {
    let (_d, root) = vault();
    let fake = Fake::new(vec![Ok(format!("  {LONG}  "))]);
    let s = run(&fake, &root, None).unwrap();
    assert_eq!(s.source, SummarySource::Agent);
    assert_eq!(s.reason, None);
    assert!(s.text.starts_with(LONG), "{}", s.text);
    assert!(s.text.contains("\n\n## Notes\n\n**Changed**\n- [[Plan]]\n"));
    assert_eq!((s.title.as_str(), s.messages), ("Plan the review", 4));
    assert_eq!(s.chat_id, ID);
    assert_eq!(s.last_message.as_deref(), Some("m2-a"));
    assert!(
        s.parent_path.ends_with(&format!("-{}.md", &ID[..8])),
        "{}",
        s.parent_path
    );
    let asked = fake.asked.borrow();
    let (_, system, prompt) = &asked[0];
    assert_eq!(system, SYSTEM_PROMPT);
    for want in [
        "User: First question.",
        "Assistant: Second answer.",
        "Notes of the conversation (Writer's own list",
        "**Changed**\n- [[Plan]]\n",
        "cite it with exactly these [[links]] and invent no other links",
        "Goal, Decisions, Work done, Files changed, Open items",
    ] {
        assert!(prompt.contains(want), "{want} in {prompt}");
    }
}

#[test]
fn a_branch_at_message_n_summarizes_up_to_n_and_no_further() {
    let (_d, root) = vault();
    let fake = Fake::new(vec![Ok(LONG.into())]);
    let s = run(&fake, &root, Some("m1-a")).unwrap();
    assert_eq!((s.messages, s.last_message.as_deref()), (2, Some("m1-a")));
    let prompt = fake.asked.borrow()[0].2.clone();
    assert!(prompt.contains("First answer.") && prompt.contains("- [[Plan]]"));
    assert!(!prompt.contains("Second question.") && !prompt.contains("Second answer."));
    // a message that is not in the chat is refused, nothing is asked
    let fake = Fake::new(vec![]);
    assert!(matches!(
        run(&fake, &root, Some("gone")),
        Err(BranchError::NoSuchMessage)
    ));
    assert!(fake.asked.borrow().is_empty());
}

#[test]
fn when_the_agent_fails_the_summary_is_the_capped_replay_and_says_so() {
    let (_d, root) = vault();
    for (failure, reason) in [
        (TitleFailure::Provider, Fallback::Provider),
        (TitleFailure::Other, Fallback::Failed),
        (TitleFailure::NoModel, Fallback::NoModel),
        (TitleFailure::Rejected, Fallback::Failed),
    ] {
        // every candidate model fails
        let fake = Fake::new(vec![Err(failure), Err(failure), Err(failure)]);
        let s = run(&fake, &root, Some("m1-a")).unwrap();
        assert_eq!(s.source, SummarySource::Replay);
        assert_eq!(s.reason, Some(reason), "{failure:?}");
        assert!(s.text.starts_with(
            "[Branched from \"Plan the review\"] The agent could not write a summary"
        ));
        assert!(
            s.text.contains("User: First question.") && s.text.contains("Assistant: First answer.")
        );
        assert!(
            !s.text.contains("Second"),
            "the replay stops at the branch point"
        );
        assert_eq!(s.messages, 2);
    }
}

#[test]
fn a_backend_with_no_program_or_off_falls_back_without_asking() {
    let (_d, root) = vault();
    for why in [Fallback::NoProgram, Fallback::Unavailable] {
        let s = summarize(Err(why), &root, ID, None, None, None, Links::default()).unwrap();
        assert_eq!((s.source, s.reason), (SummarySource::Replay, Some(why)));
        assert!(s.text.contains("Assistant: Second answer."));
    }
}

#[test]
fn a_reply_too_short_to_be_a_summary_is_a_failure_and_the_next_model_is_tried() {
    let (_d, root) = vault();
    let fake = Fake::new(vec![Ok("Plan the review".into()), Ok(LONG.into())]);
    let s = run(&fake, &root, None).unwrap();
    assert_eq!(s.source, SummarySource::Agent);
    assert_eq!(fake.asked.borrow().len(), 2);
}

#[test]
fn a_backend_that_cannot_ask_for_text_gets_the_replay() {
    struct Titles;
    impl TitleAsker for Titles {
        fn ask(&self, _: Option<&str>, _: &str, _: &str) -> Result<String, TitleFailure> {
            Ok("A title".into())
        }
    }
    let (_d, root) = vault();
    let s = summarize(
        Ok(&Titles as &dyn TitleAsker),
        &root,
        ID,
        None,
        None,
        None,
        Links::default(),
    )
    .unwrap();
    assert_eq!(
        (s.source, s.reason),
        (SummarySource::Replay, Some(Fallback::Failed))
    );
}

#[test]
fn the_chats_own_model_is_asked_first() {
    let (_d, root) = vault();
    let fake = Fake::new(vec![Ok(LONG.into())]);
    run(&fake, &root, None).unwrap();
    // the note's model (`sonnet`) comes before the cheap tier
    assert_eq!(fake.asked.borrow()[0].0.as_deref(), Some("sonnet"));
}

#[test]
fn nothing_to_summarize_and_unknown_chats_are_errors() {
    let (_d, root) = vault();
    let empty = "00000000-0000-4000-8000-000000000001";
    chat_store::save(
        &root,
        empty,
        &format!("---\nwriter-chat-id: {empty}\nwriter-chat-title: Empty\n---\n"),
        None,
    )
    .unwrap();
    let fake = Fake::new(vec![]);
    assert!(matches!(
        summarize(
            Ok(&fake as &dyn TitleAsker),
            &root,
            empty,
            None,
            None,
            None,
            Links::default()
        ),
        Err(BranchError::Empty)
    ));
    assert!(matches!(
        summarize(
            Ok(&fake as &dyn TitleAsker),
            &root,
            "00000000-0000-4000-8000-000000000009",
            None,
            None,
            None,
            Links::default()
        ),
        Err(BranchError::Store(_))
    ));
    assert!(fake.asked.borrow().is_empty());
}

#[test]
fn the_agents_text_and_the_replay_both_end_with_the_notes_section() {
    let (_d, root) = vault();
    std::fs::write(root.join("Plan.md"), "x").unwrap();
    let i = PathIndex::from_paths(["Plan.md".to_string()]);
    let links = Links {
        paths: Some(&i),
        tools: None,
    };
    let want_tail = |text: &str| {
        let tail = text
            .split("\n\n## Notes\n\n")
            .nth(1)
            .expect("a Notes section");
        assert!(
            tail.starts_with("**Changed**\n- [[Plan]]\n\n**Chat**\n- [["),
            "{tail}"
        );
        assert!(!text.contains("\n\n## Notes\n\n**Changed**\n- [[Plan]]\n\n**Chat**\n- [[Plan"));
    };
    let fake = Fake::new(vec![Ok(LONG.into())]);
    let s = summarize(
        Ok(&fake as &dyn TitleAsker),
        &root,
        ID,
        None,
        None,
        None,
        links,
    )
    .unwrap();
    assert!(s.text.starts_with(LONG));
    want_tail(&s.text);
    // the same list the agent was given, no more
    let prompt = fake.asked.borrow()[0].2.clone();
    assert!(
        prompt.contains("**Changed**\n- [[Plan]]\n\n**Chat**\n"),
        "{prompt}"
    );
    // the replay carries it too
    let r = summarize(Err(Fallback::NoProgram), &root, ID, None, None, None, links).unwrap();
    assert_eq!(r.source, SummarySource::Replay);
    want_tail(&r.text);
    // a vault with no notes of its own still links the parent chat
    let bare = summarize(
        Err(Fallback::NoProgram),
        &root,
        ID,
        None,
        None,
        None,
        Links::default(),
    )
    .unwrap();
    assert!(
        bare.text.contains("## Notes\n\n**Changed**\n- [[Plan]]"),
        "no index: the plain name"
    );
}

#[test]
fn the_candidates_share_one_deadline_and_none_is_asked_after_it() {
    let (_d, root) = vault();
    let mut fake = Fake::new(vec![Err(TitleFailure::Other), Ok(LONG.into())]);
    // every call outlasts the whole budget
    fake.takes = std::time::Duration::from_millis(2_100);
    let s = run(&fake, &root, None).unwrap();
    assert_eq!(
        fake.asked.borrow().len(),
        1,
        "the second candidate had no time left"
    );
    assert!(fake.timeouts.borrow()[0] <= TOTAL_TIMEOUT);
    assert_eq!(s.source, SummarySource::Replay);
    assert_eq!(s.reason, Some(Fallback::Failed));
}

#[test]
fn handoff_summary_bounds_notes_first_and_cuts_at_a_line() {
    let links: Vec<String> = (0..500)
        .map(|i| format!("Notes/very-long-note-name-{i:04}"))
        .collect();
    let notes = Notes::for_test("Read", links);
    let section = notes.section();
    assert!(section.chars().count() > max_summary_chars());

    // a short base keeps all of itself and only the Notes list is cut, at a whole line
    let base = "Goal: ship the review.";
    let out = handoff_summary(base, &notes);
    assert!(out.starts_with(base));
    assert!(out.chars().count() <= max_summary_chars());
    assert!(!out.contains("## Notes\n\n**Read**\n\n"));
    assert!(
        out.lines()
            .filter(|l| l.starts_with("- [["))
            .all(|l| l.ends_with("]]")),
        "no bullet is cut mid-link: {}",
        out.lines().rev().take(2).collect::<Vec<_>>().join(" | ")
    );

    // a base that already fills the cap drops the Notes list entirely
    let long_base = "b".repeat(max_summary_chars() + 50);
    let out = handoff_summary(&long_base, &notes);
    assert_eq!(out.chars().count(), max_summary_chars());
    assert_eq!(out, "b".repeat(max_summary_chars()));
    assert!(!out.contains("## Notes"));

    // the exact boundary: base + section fits exactly, one more base char trims the section
    let small_notes = Notes::for_test(
        "Read",
        vec!["Notes/small.md".into(), "Notes/other.md".into()],
    );
    let small_section = small_notes.section();
    assert!(small_section.chars().count() < max_summary_chars());
    let exact_base = "a".repeat(max_summary_chars() - small_section.chars().count());
    let out = handoff_summary(&exact_base, &small_notes);
    assert_eq!(out, format!("{exact_base}{small_section}"));
    assert_eq!(out.chars().count(), max_summary_chars());
    let one_more = format!("{exact_base}a");
    let out = handoff_summary(&one_more, &small_notes);
    assert!(out.chars().count() <= max_summary_chars());
    assert!(out.starts_with(&one_more));
    assert!(out.len() < format!("{one_more}{small_section}").len());
}

#[test]
fn the_replay_of_a_branched_chat_keeps_every_turn_even_around_a_notes_heading() {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    let id = "00000000-0000-4000-8000-0000000000aa";
    let summary = "Goal\\nship\\n\\n## Notes\\n\\n**Chat**\\n- [[Parent]]";
    let md = format!(
        "---\nwriter-chat-id: {id}\nwriter-chat-title: Child\n---\n\n\
         ## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m1\",\"at\":1,\"summaries\":[{{\"title\":\"Parent\",\"text\":\"{summary}\"}}]}} -->\n\nFirst question.\n\n\
         ## assistant · 2026-11-17 09:13\n<!-- writer:msg {{\"id\":\"m1-a\",\"at\":2,\"reason\":\"completed\"}} -->\n\nAnswer with\n\n## Notes\n\nA prose note in the middle.\n\n## After\n\nMiddle tail.\n\n\
         ## user · 2026-11-17 09:14\n<!-- writer:msg {{\"id\":\"m2\",\"at\":3}} -->\n\nSecond question.\n\n\
         ## assistant · 2026-11-17 09:15\n<!-- writer:msg {{\"id\":\"m2-a\",\"at\":4,\"reason\":\"completed\"}} -->\n\nSecond answer.\n"
    );
    chat_store::save(&root, id, &md, None).unwrap();
    let s = summarize(
        Err(Fallback::NoProgram),
        &root,
        id,
        None,
        None,
        None,
        Links::default(),
    )
    .unwrap();
    for want in [
        "First question.",
        "A prose note in the middle.",
        "Middle tail.",
        "Second question.",
        "Second answer.",
    ] {
        assert!(s.text.contains(want), "{want} lost from {}", s.text);
    }
}

fn turn(role: chat_store::Role, text: &str) -> Turn {
    Turn {
        role,
        id: "m1".into(),
        at: 0,
        reason: None,
        text: text.into(),
        context: None,
        images: None,
        steer: false,
        unsent: false,
        tools: None,
        changes: None,
        selections: Vec::new(),
        summaries: Vec::new(),
    }
}

/// A message that was never sent is no part of the transcript: with nothing else there is none.
#[test]
fn unsent_messages_alone_are_nothing_to_summarize() {
    let mut unsent = turn(chat_store::Role::User, "Never sent.");
    unsent.unsent = true;
    unsent.images = Some(vec!["a.png".into()]);
    let notes = Notes::default();
    assert!(build_prompt("Title", &[unsent.clone()], &notes, None).is_none());
    let mut sent = turn(chat_store::Role::User, "");
    sent.images = Some(vec!["Projects/Demo/pics/a.png".into()]);
    let p = build_prompt("Title", &[unsent, sent], &notes, Some("Projects/Demo")).unwrap();
    assert!(
        p.contains("(attached: pics/a.png)") && !p.contains("Never sent."),
        "{p}"
    );
}

#[test]
fn note_whitespace_set_covers_prompt_and_handoff_text() {
    let notes = Notes::default();
    let feff_only = vec![turn(chat_store::Role::User, "\u{FEFF}")];
    assert!(build_prompt("Title", &feff_only, &notes, None).is_none());
    let mixed = vec![
        turn(chat_store::Role::User, "Hello\u{FEFF}world"),
        turn(chat_store::Role::Assistant, "Reply\u{FEFF}"),
    ];
    let p = build_prompt("Title", &mixed, &notes, None).unwrap();
    assert!(p.contains("Assistant: Reply\n"), "{p}");
    assert!(!p.contains("Reply\u{FEFF}"), "{p}");
    assert_eq!(handoff_summary("Goal.\u{FEFF}", &notes), "Goal.");
}
