//! What the native dialogs about a server say (`SPECs/server-mode-spec.md` §5.2). Only the user may
//! let another server take a known one's place, or take one off this computer: its name would be
//! free for another one. The page cannot answer these for them.

use super::store::{HostRecord, WaitingChats};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Question {
    pub title: &'static str,
    pub message: String,
    /// The confirming button: what it does.
    pub yes: &'static str,
}

/// What is behind the container name of a record. Only a container that says it is the record's own
/// is stopped and removed, with its volumes: another server can have taken the name. When it is
/// gone, only the volumes that say so themselves are the record's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Behind {
    /// The record names no container: the server was added by hand.
    NoContainer,
    /// The container made by the record's setup.
    Own,
    /// No container has the name. The volumes of the record that are still there: those its setup
    /// made, and those that nothing shows to be its own.
    Gone {
        own: Vec<String>,
        others: Vec<String>,
    },
    /// The container of another setup, or one Writer did not make.
    Other,
    /// A record from before containers were labelled: nothing says whose the container is.
    Unknown,
}

pub(crate) fn replace(server: &str, address: &str) -> Question {
    Question {
        yes: "Replace",
        title: "Replace this server?",
        message: format!(
            "Another server at {address} would take the place of \u{201c}{server}\u{201d}. The secrets, logins and chats you send to it would go there. Allow this only if you set the server up again yourself.",
        ),
    }
}

pub(crate) fn remove(
    host: &HostRecord,
    chats: &WaitingChats,
    delete_volumes: bool,
    behind: &Behind,
) -> Question {
    let left = what_goes(host, delete_volumes, behind);
    about(host, chats, "Remove this server?", &left, "Remove")
}

pub(crate) fn forget(host: &HostRecord, chats: &WaitingChats) -> Question {
    about(
        host,
        chats,
        "Forget this server?",
        "The server may still be running.",
        "Forget",
    )
}

/// What the removal does besides taking the entry off this computer, or that it does nothing else.
fn what_goes(host: &HostRecord, delete_volumes: bool, behind: &Behind) -> String {
    match behind {
        Behind::Own if !delete_volumes => {
            "Its volumes are kept, including the agent logins.".into()
        }
        Behind::Own => deleted(host, host.vault_volume.is_some(), true),
        Behind::NoContainer => {
            "Only the entry here is removed: the server itself is left as it is.".into()
        }
        Behind::Other => {
            "Another container has the name of its container now. Only the entry here is removed."
                .into()
        }
        Behind::Gone { own, others } => {
            let is_own = |volume: &Option<String>| {
                let volume = volume.as_deref().map(str::trim);
                delete_volumes && own.iter().any(|v| Some(v.as_str()) == volume)
            };
            let goes = deleted(host, is_own(&host.vault_volume), is_own(&host.data_volume));
            let mut left = format!("Its container is not there any more. {goes}");
            let kept = own.iter().filter(|_| !delete_volumes).chain(others);
            if let Some(volumes) = the_volumes(&kept.map(String::as_str).collect::<Vec<_>>()) {
                left.push_str(&format!(" To delete {volumes}, use Docker."));
            }
            left
        }
        Behind::Unknown => {
            let container = host.container_name().unwrap_or_default();
            let and =
                the_volumes(&host.volumes()).map_or_else(String::new, |v| format!(" and {v}"));
            format!("Only the entry here is removed: Writer cannot tell that the container {container} is this server\u{2019}s. To delete it{and}, use Docker.")
        }
    }
}

/// What is lost with the volumes that go: the one with the notes, the one with the logins.
fn deleted(host: &HostRecord, notes: bool, logins: bool) -> String {
    match (notes, logins) {
        (true, true) => "The notes in its vault are deleted for good, and the agent logins.",
        (true, false) => "The notes in its vault are deleted for good.",
        (false, true) if host.vault_volume.is_none() => {
            "The agent logins are deleted with its volume. The folder of its vault is kept."
        }
        (false, true) => "The agent logins are deleted with its volume.",
        (false, false) => "Only the entry here is removed.",
    }
    .into()
}

fn the_volumes(names: &[&str]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(format!("the volume {one}")),
        all => Some(format!("the volumes {}", all.join(" and "))),
    }
}

fn about(
    host: &HostRecord,
    chats: &WaitingChats,
    title: &'static str,
    left: &str,
    yes: &'static str,
) -> Question {
    let mut message = format!("\u{201c}{}\u{201d} at {}. {left}", host.name, host.address);
    for sentence in waiting(chats) {
        message.push(' ');
        message.push_str(&sentence);
    }
    Question {
        title,
        message,
        yes,
    }
}

/// What happens to the chats the server has not received: a sentence for those that come back and
/// one for each vault that cannot be read in full: not there, or with a folder or note that cannot be
/// read.
fn waiting(chats: &WaitingChats) -> Vec<String> {
    let count = |n: usize| format!("{n} {}", if n == 1 { "chat" } else { "chats" });
    let away: usize = chats.away.iter().map(|a| a.chats).sum();
    let back = chats.count.saturating_sub(away);
    let mut out = Vec::new();
    if back > 0 {
        let come = if back == 1 { "comes" } else { "come" };
        out.push(format!(
            "{} it has not received {come} back to this computer.",
            count(back)
        ));
    }
    out.extend(chats.away.iter().map(|a| {
        format!(
            "{} in \u{201c}{}\u{201d} cannot come back: that vault cannot be read in full now.",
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

    fn host(container: bool) -> HostRecord {
        let mut record = serde_json::json!({
            "id": "host-1", "name": "Studio", "address": "127.0.0.1:8443", "hostId": "h1", "deviceId": "d1"
        });
        if container {
            record["container"] = "writer-server".into();
        }
        serde_json::from_value(record).unwrap()
    }

    fn chats(count: usize, away: &[(&str, usize)]) -> WaitingChats {
        let away = away.iter().map(|(vault, chats)| AwayChats {
            vault: vault.to_string(),
            chats: *chats,
        });
        WaitingChats {
            count,
            away: away.collect(),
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
            remove(&host(false), &chats(0, &[]), false, &Behind::NoContainer),
            &["the server itself is left as it is"],
        );
        says(
            remove(&host(true), &chats(1, &[]), false, &Behind::Own),
            &[
                "volumes are kept",
                "1 chat it has not received comes back to this computer.",
            ],
        );
        let some = says(
            remove(
                &host(true),
                &chats(3, &[("Notes", 1)]),
                true,
                &Behind::Own,
            ),
            &[
                "The agent logins are deleted",
                "2 chats it has not received come back",
                "1 chat in \u{201c}Notes\u{201d} cannot come back: that vault cannot be read in full now.",
            ],
        );
        assert!(!some.contains("The notes"), "{some}");
        let none = chats(0, &[]);
        let mut with_vault = host(true);
        with_vault.data_volume = Some("writer-data".into());
        with_vault.vault_volume = Some("writer-vault".into());
        let notes = says(
            remove(&with_vault, &none, true, &Behind::Own),
            &["The notes in its vault are deleted for good"],
        );
        assert!(!notes.contains("kept"), "{notes}");
        let gone = |own: &[&str], others: &[&str]| Behind::Gone {
            own: own.iter().map(|v| v.to_string()).collect(),
            others: others.iter().map(|v| v.to_string()).collect(),
        };
        // what is not shown to be its own is left, and the question says so
        for (behind, part) in [
            (
                gone(&[], &["writer-data", "writer-vault"]),
                "To delete the volumes writer-data and writer-vault, use Docker.",
            ),
            (Behind::Other, "Another container has the name"),
            (
                Behind::Unknown,
                "To delete it and the volumes writer-data and writer-vault, use Docker.",
            ),
        ] {
            let left = says(
                remove(&with_vault, &none, true, &behind),
                &["nly the entry here is removed", part],
            );
            assert!(!left.contains("deleted for good"), "{left}");
        }
        // without its container, only what its own volumes hold is said to go
        for (delete, behind, parts, not) in [
            (
                true,
                gone(&["writer-vault"], &[]),
                vec!["The notes in its vault are deleted for good."],
                "Docker",
            ),
            (
                true,
                gone(&["writer-data"], &["writer-vault"]),
                vec![
                    "The agent logins are deleted with its volume. To delete the volume writer-vault, use Docker.",
                ],
                "notes",
            ),
            (
                false,
                gone(&["writer-vault"], &[]),
                vec!["Only the entry here is removed. To delete the volume writer-vault, use Docker."],
                "deleted for good",
            ),
            (true, gone(&[], &[]), vec!["Only the entry here is removed."], "Docker"),
        ] {
            let said = says(remove(&with_vault, &none, delete, &behind), &parts);
            assert!(!said.contains(not), "{said}");
        }
        // the button says what it does
        let yes = remove(&with_vault, &none, true, &Behind::Own).yes;
        assert_eq!(yes, "Remove");
        assert_eq!(forget(&with_vault, &none).yes, "Forget");
        assert_eq!(replace("Studio", "127.0.0.1:8443").yes, "Replace");
        let none_back = says(
            forget(&host(true), &chats(2, &[("Notes", 2)])),
            &["may still be running", "2 chats in \u{201c}Notes\u{201d}"],
        );
        assert!(!none_back.contains("has not received"), "{none_back}");
    }
}
