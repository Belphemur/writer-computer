//! The one short line the agent hears when the user answers a card it waits on (a request for a
//! secret, the approval of an online run, a feature's review such as a skill write). Built here,
//! from a typed outcome, and nowhere else: the runner keeps the line in its notes (`secret_notes`)
//! and delivers it as a message of its own on an idle chat, or with the next message of a running
//! turn (`Session::resume_with_notes`, `AgentSessions::outgoing`). A line names the tool and the
//! skill or secret by name, never a value, a path or a text the user typed.

/// What the user did with a feature's review of a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// Approved (once or for good). A call that waited on the card hears this as its own answer
    /// (`CardNote::answer`) and does the work; as a note it is the safety net for a card answered
    /// with no live waiter, where the agent's own retry spends the ticket.
    Approved,
    Denied,
}

/// Who heard a card's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// A call that waited on the card took the answer: it (or its continuation) does the work.
    Waiter,
    /// Nobody waited: the agent hears a note with its next message.
    Note,
    /// The chat has ended: nobody hears it.
    Gone,
}

/// A card closed, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardNote {
    /// A feature's review of `tool` for `name` (the Skills feature's `skill_update` of `jira-api`).
    /// As a note: the safety net for a card answered with no live waiter, not the normal path.
    Review {
        tool: String,
        name: String,
        outcome: ReviewOutcome,
    },
    /// The approval of an online run (`with_secrets`: it names secrets). As a note: the safety net
    /// for a card answered with no live waiter, not the normal path.
    Run {
        with_secrets: bool,
        outcome: ReviewOutcome,
    },
    /// "Allow for this chat" of a run's secrets (ADR 2026-12-02, addendum D7): the exact set, for
    /// any code, until the chat ends. As a note: the safety net for a card answered with no live
    /// waiter, not the normal path.
    RunForChat {
        secrets: Vec<String>,
        /// The folders of the home folder it reads (ADR 2026-12-04), as lines.
        folders: Vec<String>,
    },
    /// "Keep these changes?" of a skill run's data (`kept`: the user said yes). A call that waits
    /// on it hears the yes as its approval; as a note (nobody waited any more) it reports only the
    /// user's choice: a yes recorded as the wait ended may or may not have been applied, and the
    /// agent may never get the run's result, so it says to check the files. It never asks the
    /// agent to call again.
    Keep { name: String, kept: bool },
    /// The call that asked for a run ended after the user approved it (its caller went away; a
    /// running sandbox cannot be stopped): the run may have gone on and its output was lost.
    RunLost,
    /// A request card for secrets closed (ADR 2026-12-02, addendum of 2026-12-03; ADR
    /// 2026-12-13 dated note on update requests): the names that were added (stored, or an
    /// existing secret granted), the ones updated (a stored value replaced on an update
    /// request), and the ones that were neither, in the card's order. `muted`: the user also
    /// asked not to be asked again in this chat.
    Secrets {
        added: Vec<String>,
        updated: Vec<String>,
        not_added: Vec<String>,
        not_updated: Vec<String>,
        muted: bool,
    },
}

/// Names as the agent reads them: `A`, `B`. The one place the list is made (the notes and the
/// answer of a call that waited).
pub fn quoted<S: AsRef<str>>(names: &[S]) -> String {
    names
        .iter()
        .map(|n| format!("`{}`", n.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// "The user added `A`, `B`." / "The user updated `A`." / "The user added `A` and updated `B`." /
/// "The user added `A`; `B` was not added." / "The user did not add `A`."; any refusal tells the
/// agent not to retry; a muted card ends with what that means.
fn secrets_text(
    added: &[String],
    updated: &[String],
    not_added: &[String],
    not_updated: &[String],
    muted: bool,
) -> String {
    let was_were = |names: &[String]| if names.len() == 1 { "was" } else { "were" };
    let mut out = match (added.is_empty(), updated.is_empty()) {
        (false, true) => format!("The user added {}.", quoted(added)),
        (true, false) => format!("The user updated {}.", quoted(updated)),
        (false, false) => format!(
            "The user added {} and updated {}.",
            quoted(added),
            quoted(updated)
        ),
        (true, true) if !not_added.is_empty() && !not_updated.is_empty() => format!(
            "The user did not add {} or update {}.",
            quoted(not_added),
            quoted(not_updated)
        ),
        (true, true) if !not_added.is_empty() => {
            format!("The user did not add {}.", quoted(not_added))
        }
        (true, true) => format!("The user did not update {}.", quoted(not_updated)),
    };
    if !added.is_empty() || !updated.is_empty() {
        if !not_added.is_empty() {
            out.pop();
            out.push_str(&format!(
                "; {} {} not added.",
                quoted(not_added),
                was_were(not_added)
            ));
        }
        if !not_updated.is_empty() {
            out.pop();
            out.push_str(&format!(
                "; {} {} not updated.",
                quoted(not_updated),
                was_were(not_updated)
            ));
        }
    }
    if muted {
        out.pop();
        out.push_str(" and asked not to be asked for secrets in this chat.");
    }
    if !not_updated.is_empty() || !not_added.is_empty() {
        out.push_str(" Don't retry; ask the user what they want instead.");
    }
    out
}

impl CardNote {
    /// What a call that waited on this card is answered with: the approval (the call then does
    /// what the card was for), or the line itself.
    pub fn answer(&self) -> crate::ipc::CardAnswer {
        use crate::ipc::CardAnswer;
        let approved = matches!(
            self,
            CardNote::Review {
                outcome: ReviewOutcome::Approved,
                ..
            } | CardNote::Run {
                outcome: ReviewOutcome::Approved,
                ..
            } | CardNote::RunForChat { .. }
                | CardNote::Keep { kept: true, .. }
        );
        if approved {
            return CardAnswer::Approved;
        }
        CardAnswer::Said {
            text: self.text(),
            // a secret request that closed with some or none stored is an answer, not a failure
            ok: matches!(self, CardNote::Secrets { .. }),
        }
    }

    pub fn text(&self) -> String {
        match self {
            CardNote::Review {
                tool,
                name,
                outcome: ReviewOutcome::Approved,
            } => format!(
                "The user approved {tool} of `{name}`: call it again with the same arguments now."
            ),
            CardNote::Review {
                tool,
                name,
                outcome: ReviewOutcome::Denied,
            } => format!(
                "The user denied {tool} of `{name}`; don't retry it, ask them what they want instead."
            ),
            CardNote::Run {
                with_secrets,
                outcome,
            } => {
                let what = if *with_secrets {
                    "the secrets for the run"
                } else {
                    "the run"
                };
                if *outcome == ReviewOutcome::Approved {
                    format!(
                        "The user approved {what}: call run_python again with the same arguments."
                    )
                } else {
                    format!("The user denied {what}; don't retry it, ask them what they want instead.")
                }
            }
            CardNote::RunForChat { secrets, folders } if folders.is_empty() => {
                let names = quoted(secrets);
                format!(
                    "The user allowed {names} for runs in this chat: call run_python again with the same arguments. \
                     A later run that uses exactly these secrets needs no approval; one that adds another asks again."
                )
            }
            CardNote::RunForChat { secrets, folders } => {
                let mut what = Vec::new();
                if !secrets.is_empty() {
                    what.push(format!("the secrets {}", quoted(secrets)));
                }
                what.push(format!("the folders {}", quoted(folders)));
                format!(
                    "The user allowed {} for runs in this chat: call run_python again with the same arguments. \
                     A later run that uses exactly these needs no approval; one that adds another asks again.",
                    what.join(" and ")
                )
            }
            CardNote::Keep { name, kept: true } => format!(
                "The user chose to keep the data changes of `{name}` after its call stopped waiting; check the files (or the Changes card) before relying on them. Don't run it again for that."
            ),
            CardNote::Keep { name, kept: false } => format!(
                "The user chose not to keep the data changes of `{name}`; don't run it again for that."
            ),
            CardNote::RunLost => "Your call ended after the user approved its run, so the run was stopped with it and wrote nothing to the vault.".into(),
            CardNote::Secrets {
                added,
                updated,
                not_added,
                not_updated,
                muted,
            } => secrets_text(added, updated, not_added, not_updated, *muted),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(outcome: ReviewOutcome) -> String {
        CardNote::Review {
            tool: "skill_update".into(),
            name: "jira-api".into(),
            outcome,
        }
        .text()
    }

    /// The keep card's note reports the user's choice without asking the agent to call again, and
    /// never points at a run result the agent may not get: after a yes it says to check the files.
    /// A yes to a waiting call is its approval.
    #[test]
    fn a_keep_answer_heard_as_a_note_says_what_the_user_chose() {
        let note = |kept| CardNote::Keep {
            name: "tables".into(),
            kept,
        };
        assert!(note(true).text()
            == "The user chose to keep the data changes of `tables` after its call stopped waiting; check the files (or the Changes card) before relying on them. Don't run it again for that.");
        assert!(!note(true).text().contains("report"));
        assert!(note(false).text()
            == "The user chose not to keep the data changes of `tables`; don't run it again for that.");
        for kept in [true, false] {
            assert!(!note(kept).text().contains("call it again"));
        }
        assert_eq!(note(true).answer(), crate::ipc::CardAnswer::Approved);
    }

    #[test]
    fn every_card_says_what_happened_and_what_to_do_without_a_value() {
        assert_eq!(
            review(ReviewOutcome::Approved),
            "The user approved skill_update of `jira-api`: call it again with the same arguments now."
        );
        assert_eq!(
            review(ReviewOutcome::Denied),
            "The user denied skill_update of `jira-api`; don't retry it, ask them what they want instead."
        );
        let (yes, no) = (ReviewOutcome::Approved, ReviewOutcome::Denied);
        let run = |with_secrets, outcome| {
            CardNote::Run {
                with_secrets,
                outcome,
            }
            .text()
        };
        assert_eq!(
            run(false, no),
            "The user denied the run; don't retry it, ask them what they want instead."
        );
        assert_eq!(
            run(true, no),
            "The user denied the secrets for the run; don't retry it, ask them what they want instead."
        );
        assert!(run(true, yes)
            .starts_with("The user approved the secrets for the run: call run_python again"));
        assert_eq!(
            CardNote::RunForChat {
                secrets: vec!["A".into(), "B".into()],
                folders: vec![],
            }
            .text(),
            "The user allowed `A`, `B` for runs in this chat: call run_python again with the same arguments. A later run that uses exactly these secrets needs no approval; one that adds another asks again."
        );
        assert_eq!(
            CardNote::RunLost.text(),
            "Your call ended after the user approved its run, so the run was stopped with it and wrote nothing to the vault."
        );
        let names = |l: &[&str]| l.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let secrets = |added: &[&str], not_added: &[&str], muted| {
            CardNote::Secrets {
                added: names(added),
                updated: vec![],
                not_added: names(not_added),
                not_updated: vec![],
                muted,
            }
            .text()
        };
        let line = "the secrets line does not say what happened";
        assert!(
            secrets(&["K"], &[], false) == "The user added `K`.",
            "{line}"
        );
        assert!(
            secrets(&["A", "B"], &[], false) == "The user added `A`, `B`.",
            "{line}"
        );
        assert!(
            secrets(&["A"], &["B"], false)
                == "The user added `A`; `B` was not added. Don't retry; ask the user what they want instead.",
            "{line}"
        );
        assert!(
            secrets(&["A"], &["B", "C"], false)
                == "The user added `A`; `B`, `C` were not added. Don't retry; ask the user what they want instead.",
            "{line}"
        );
        assert!(
            secrets(&[], &["K"], false)
                == "The user did not add `K`. Don't retry; ask the user what they want instead.",
            "{line}"
        );
        assert!(
            secrets(&[], &["K"], true)
                == "The user did not add `K` and asked not to be asked for secrets in this chat. Don't retry; ask the user what they want instead.",
            "{line}"
        );
        // update requests: an update the user made or didn't, and the plain "don't retry"
        let update =
            |added: &[&str], updated: &[&str], not_added: &[&str], not_updated: &[&str], muted| {
                CardNote::Secrets {
                    added: names(added),
                    updated: names(updated),
                    not_added: names(not_added),
                    not_updated: names(not_updated),
                    muted,
                }
                .text()
            };
        assert_eq!(
            update(&[], &["K"], &[], &[], false),
            "The user updated `K`."
        );
        assert_eq!(
            update(&[], &["A", "B"], &[], &[], false),
            "The user updated `A`, `B`."
        );
        assert_eq!(
            update(&["A"], &["B"], &[], &[], false),
            "The user added `A` and updated `B`."
        );
        assert_eq!(
            update(&[], &["A"], &[], &["B"], false),
            "The user updated `A`; `B` was not updated. Don't retry; ask the user what they want instead."
        );
        assert_eq!(
            update(&[], &[], &["B"], &["C"], false),
            "The user did not add `B` or update `C`. Don't retry; ask the user what they want instead."
        );
        assert_eq!(
            update(&[], &[], &["K"], &[], true),
            "The user did not add `K` and asked not to be asked for secrets in this chat. Don't retry; ask the user what they want instead."
        );
        // a mixed card whose update succeeds and whose add row is declined also tells not to retry
        assert_eq!(
            update(&["A"], &["B"], &["C"], &[], false),
            "The user added `A` and updated `B`; `C` was not added. Don't retry; ask the user what they want instead."
        );
        assert_eq!(
            update(&[], &[], &[], &["K"], false),
            "The user did not update `K`. Don't retry; ask the user what they want instead."
        );
        assert_eq!(
            update(&[], &[], &[], &["K"], true),
            "The user did not update `K` and asked not to be asked for secrets in this chat. Don't retry; ask the user what they want instead."
        );
        // never a value, whichever wording is picked
        assert!(!update(&["A"], &["B"], &["C"], &["D"], false).contains("value"));
    }
}
