//! What the native dialogs about a server say (`SPECs/server-mode-spec.md` §5.2). Only the user may
//! let another server take a known one's place, or take one off this computer: its name would be
//! free for another one. The page cannot answer these for them.

use super::store::HostSummary;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Question {
    pub title: &'static str,
    pub message: String,
}

pub(crate) fn replace(server: &str, address: &str) -> Question {
    Question {
        title: "Replace this server?",
        message: format!(
            "Another server at {address} would take the place of \u{201c}{server}\u{201d}. The secrets, logins and chats you send to it would go there. Allow this only if you set the server up again yourself.",
        ),
    }
}

pub(crate) fn remove(host: &HostSummary, delete_volumes: bool) -> Question {
    let left = if delete_volumes {
        "Its volumes are deleted with all that is in them, including the agent logins."
    } else if host.host.container.is_some() {
        "Its volumes are kept, including the agent logins."
    } else {
        "The server itself keeps running."
    };
    about(host, "Remove this server?", left)
}

pub(crate) fn forget(host: &HostSummary) -> Question {
    about(
        host,
        "Forget this server?",
        "The server may still be running.",
    )
}

fn about(host: &HostSummary, title: &'static str, left: &str) -> Question {
    let mut message = format!(
        "\u{201c}{}\u{201d} at {}. {left}",
        host.host.name, host.host.address
    );
    for sentence in waiting(host) {
        message.push(' ');
        message.push_str(&sentence);
    }
    Question { title, message }
}

/// What happens to the chats the server has not received: a sentence for those that come back and
/// one for each vault that is not there.
fn waiting(host: &HostSummary) -> Vec<String> {
    let count = |n: usize| format!("{n} {}", if n == 1 { "chat" } else { "chats" });
    let away: usize = host.waiting_away.iter().map(|a| a.chats).sum();
    let back = host.waiting_chats.saturating_sub(away);
    let mut out = Vec::new();
    if back > 0 {
        let come = if back == 1 { "comes" } else { "come" };
        out.push(format!(
            "{} it has not received {come} back to this computer.",
            count(back)
        ));
    }
    out.extend(host.waiting_away.iter().map(|a| {
        format!(
            "{} in \u{201c}{}\u{201d} cannot come back: that vault is not here.",
            count(a.chats),
            a.vault
        )
    }));
    out
}

#[cfg(test)]
mod tests {
    use super::super::store::AwayChats;
    use super::*;

    fn host(container: bool, waiting_chats: usize, away: &[(&str, usize)]) -> HostSummary {
        let mut record = serde_json::json!({
            "id": "host-1", "name": "Studio", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"
        });
        if container {
            record["container"] = "writer-server".into();
        }
        HostSummary {
            host: serde_json::from_value(record).unwrap(),
            waiting_chats,
            waiting_away: away
                .iter()
                .map(|(vault, chats)| AwayChats {
                    vault: vault.to_string(),
                    chats: *chats,
                })
                .collect(),
            address_was: None,
            operation: None,
        }
    }

    #[test]
    fn a_removal_says_which_server_and_what_becomes_of_it_and_its_chats() {
        let says = |question: Question, parts: &[&str]| {
            for part in ["\u{201c}Studio\u{201d}", "127.0.0.1:8443"]
                .iter()
                .chain(parts)
            {
                assert!(question.message.contains(part), "{question:?}");
            }
            question.message
        };
        says(
            remove(&host(false, 0, &[]), false),
            &["The server itself keeps running."],
        );
        says(
            remove(&host(true, 1, &[]), false),
            &[
                "volumes are kept",
                "1 chat it has not received comes back to this computer.",
            ],
        );
        let some = says(
            remove(&host(true, 3, &[("Notes", 1)]), true),
            &[
                "volumes are deleted",
                "2 chats it has not received come back",
                "1 chat in \u{201c}Notes\u{201d} cannot come back",
            ],
        );
        assert!(!some.contains("kept"), "{some}");
        let none_back = says(
            forget(&host(true, 2, &[("Notes", 2)])),
            &["may still be running", "2 chats in \u{201c}Notes\u{201d}"],
        );
        assert!(!none_back.contains("has not received"), "{none_back}");
    }
}
