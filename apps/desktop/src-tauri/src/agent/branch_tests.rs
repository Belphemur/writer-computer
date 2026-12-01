use super::*;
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
    summarize(Ok(fake as &dyn TitleAsker), root, ID, upto, None, None)
}

#[test]
fn the_agent_writes_the_summary_from_the_whole_note() {
    let (_d, root) = vault();
    let fake = Fake::new(vec![Ok(format!("  {LONG}  "))]);
    let s = run(&fake, &root, None).unwrap();
    assert_eq!(s.source, SummarySource::Agent);
    assert_eq!(s.reason, None);
    assert_eq!(s.text, LONG);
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
        "Files changed during the conversation:\n- Plan.md (modified)",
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
    assert!(prompt.contains("First answer.") && prompt.contains("Plan.md"));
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
        let s = summarize(Err(why), &root, ID, None, None, None).unwrap();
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
    let s = summarize(Ok(&Titles as &dyn TitleAsker), &root, ID, None, None, None).unwrap();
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
        summarize(Ok(&fake as &dyn TitleAsker), &root, empty, None, None, None),
        Err(BranchError::Empty)
    ));
    assert!(matches!(
        summarize(
            Ok(&fake as &dyn TitleAsker),
            &root,
            "00000000-0000-4000-8000-000000000009",
            None,
            None,
            None
        ),
        Err(BranchError::Store(_))
    ));
    assert!(fake.asked.borrow().is_empty());
}

#[test]
fn the_changed_files_are_listed_once_with_their_status() {
    let (_d, root) = vault();
    let (_, md) = chat_store::load(&root, ID).unwrap();
    let turns = chat_store::turns_of(&md);
    assert_eq!(
        changed_files(&turns),
        vec!["Plan.md (modified)".to_string()]
    );
    let mut twice = turns.clone();
    twice.extend(turns);
    assert_eq!(changed_files(&twice).len(), 1);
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
