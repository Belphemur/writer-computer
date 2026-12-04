//! A read-only role stays read-only in Writer's own decision (ADR 2026-12-02, addendum 2026-12-04,
//! `SPECs/agent-roles-spec.md`). On the shell route a role that reads with Writer's tools holds the
//! shell (`roles::role_tools_on`), and the role prompt asking it to only read is not a guard.
//! The shell gate's hook answers for every call, so a call made by a sub-agent of a `readOnly` role
//! is confined here, at the call-author step, after the gate decided: only a command that reads
//! goes on (a read-only shell command, or a `writer` command that does not write); an ask, a
//! rewrite whose rest asks, and a rewrite into a writing `writer` command become a deny, in every
//! permission mode. The main agent's calls are never passed through here. Pure, Tauri-free.

use super::shell_gate::{Decision, Rest};
use super::{shell_readonly, shell_writer};
use crate::cli::registry;
use std::path::Path;

/// What the agent reads when its call is refused.
pub const REASON: &str = "This call may be a read-only sub-agent's: a command that writes or needs approval is not run here. Report what you found, and let the main agent make the change.";

/// Is `command` one `writer` command that does not write (a read tool of the registry)?
fn reads_with_writer(command: &str) -> bool {
    shell_writer::classify(command, None)
        .and_then(|c| registry::find(&c.command))
        .is_some_and(|spec| !spec.writes)
}

fn deny() -> Decision {
    Decision::Deny {
        reason: REASON.into(),
        redirect: None,
    }
}

/// The gate's `decision` on `command`, for a call made by a read-only sub-agent.
pub fn confine(decision: Decision, command: &str, root: &Path) -> Decision {
    match decision {
        Decision::Deny { .. } => decision,
        Decision::Allow | Decision::Ask => {
            if reads_with_writer(command) || shell_readonly::is_read_only(command, Some(root)) {
                decision
            } else {
                deny()
            }
        }
        Decision::Rewrite {
            ref command, rest, ..
        } => {
            if rest == Rest::Ask
                || !reads_with_writer(command) && !shell_readonly::is_read_only(command, Some(root))
            {
                deny()
            } else {
                decision
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> &'static Path {
        Path::new("/vault")
    }

    fn denied(d: &Decision) -> bool {
        matches!(d, Decision::Deny { reason, .. } if reason.contains("read-only sub-agent"))
    }

    #[test]
    fn a_read_goes_on_and_a_write_or_an_ask_is_denied_in_whatever_the_gate_said() {
        // an explorer's search, a read-only shell command
        for ok in [
            "writer search query=savings",
            "writer files",
            "ls notes",
            "cat a.md",
        ] {
            for d in [Decision::Allow, Decision::Ask] {
                assert_eq!(confine(d.clone(), ok, root()), d, "{ok}");
            }
        }
        // a command that removes, a writing Writer command, anything not understood
        for bad in [
            "rm x.md",
            "writer delete path=x.md",
            "echo hi > x.md",
            "curl example.org",
        ] {
            for d in [Decision::Allow, Decision::Ask] {
                assert!(denied(&confine(d, bad, root())), "{bad}");
            }
        }
        // the gate's own deny stands
        let own = Decision::Deny {
            reason: "use the Writer tool".into(),
            redirect: None,
        };
        assert_eq!(confine(own.clone(), "python3 x.py", root()), own);
    }

    #[test]
    fn a_rewrite_goes_on_only_when_it_reads_and_its_rest_does_not_ask() {
        let rewrite = |command: &str, rest| Decision::Rewrite {
            command: command.into(),
            note: "n".into(),
            rest,
        };
        let ok = rewrite("writer run_python code='1'", Rest::Allow);
        assert_eq!(confine(ok.clone(), "python3 -c 1", root()), ok);
        assert!(denied(&confine(
            rewrite("writer run_python code='1'", Rest::Ask),
            "python3 -c 1; rm x",
            root()
        )));
        assert!(denied(&confine(
            rewrite("writer delete path=x", Rest::Allow),
            "x",
            root()
        )));
    }
}
