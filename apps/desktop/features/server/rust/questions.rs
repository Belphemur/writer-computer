//! What the native dialogs about a server say (`SPECs/server-mode-spec.md` §5.2). Only the user may
//! let another server take a known one's place, or take one off this computer: its name would be
//! free for another one. The page cannot answer these for them.

use super::store::{DeployKey, HostRecord, WaitingChats};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Question {
    pub title: &'static str,
    pub message: String,
    /// The confirming button: what it does.
    pub yes: &'static str,
}

impl Question {
    /// Says too that the deploy keys Writer added for the server go.
    pub(super) fn with_keys(mut self, keys: &[DeployKey]) -> Self {
        let mut sites: Vec<&str> = Vec::new();
        for key in keys.iter().filter(|k| k.title.is_some()) {
            if !sites.contains(&key.site.as_str()) {
                sites.push(&key.site);
            }
        }
        if !sites.is_empty() {
            let on = sites.join(" and ");
            self.message
                .push_str(&format!(" Its deploy key on {on} is removed too."));
        }
        self
    }
}

/// `keys`: every one of the host's that `site` does not publish, as `RSA SHA256:...`.
pub(super) fn trust_host_key(site: &str, host: &str, keys: &[String]) -> Question {
    let these = match keys.len() {
        1 => "This is not a key",
        _ => "These are not keys",
    };
    Question {
        title: "Trust it anyway?",
        yes: "Trust",
        message: format!(
            "{these} {site} publishes: {host}, {}. Something between the server and {site} may be answering. The server would send the notes to it.",
            keys.join(", ")
        ),
    }
}

/// `repo`: `owner/repo`.
pub(super) fn add_key(host: &HostRecord, repo: &str, site: &str) -> Question {
    Question {
        title: "Add a write key?",
        yes: "Add",
        message: format!(
            "Add a write key to {repo} on {site}? \u{201c}{}\u{201d} can then read and change that repository.",
            host.name
        ),
    }
}

pub(super) fn remove_remote(host: &HostRecord, remote: Option<&str>) -> Question {
    let Some(remote) = remote else {
        return Question {
            title: "Forget this deploy key?",
            yes: "Forget",
            message: format!(
                "\u{201c}{}\u{201d} forgets its key. Its notes and versions stay on the server.",
                host.name
            ),
        };
    };
    Question {
        title: "Remove this remote?",
        yes: "Remove",
        message: format!(
            "\u{201c}{}\u{201d} stops syncing from {remote}. Its notes and versions stay on the server.",
            host.name
        ),
    }
}

/// What is behind the container name of a record. Only a container that says it is the record's own
/// is stopped and removed, with its volumes: another server can have taken the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Behind {
    /// The record names no container: the server was added by hand.
    NoContainer,
    /// The container made by the record's setup.
    Own,
    /// No container has the name.
    Gone,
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
        // Docker is not asked, so this holds whether the server runs or its container is gone
        "If the server still runs, it is left running.",
        "Forget",
    )
}

/// What the removal does besides taking the entry off this computer, or that it does nothing else.
fn what_goes(host: &HostRecord, delete_volumes: bool, behind: &Behind) -> String {
    let volumes = the_volumes(&host.volumes());
    match behind {
        Behind::Own => match volumes.filter(|_| delete_volumes) {
            Some(volumes) => deleted(host, &volumes),
            None => "Its volumes are kept, including the agent logins.".into(),
        },
        Behind::NoContainer => {
            "Only the entry here is removed: the server itself is left as it is.".into()
        }
        Behind::Other => {
            "Another container has the name of its container now. Only the entry here is removed."
                .into()
        }
        Behind::Gone => {
            let mut left =
                "Its container is not there any more. Only the entry here is removed.".to_string();
            if let Some(volumes) = volumes {
                left.push_str(&format!(" To delete {volumes}, use Docker."));
            }
            left
        }
        Behind::Unknown => {
            let container = host.container_name().unwrap_or_default();
            let and = volumes.map_or_else(String::new, |v| format!(" and {v}"));
            format!("Only the entry here is removed: Writer cannot tell that the container {container} is this server\u{2019}s. To delete it{and}, use Docker.")
        }
    }
}

/// That `volumes` go, and what is lost with them. A setup takes a volume that is there already, and
/// nothing records that it was: the question says that this goes too.
fn deleted(host: &HostRecord, volumes: &str) -> String {
    if host.vault_volume().is_some() {
        format!("This deletes {volumes} for good, with the notes in its vault and the agent logins, and with everything they held before this server was set up.")
    } else {
        format!("This deletes {volumes} for good, with the agent logins and everything it held before this server was set up. The folder of its vault is kept.")
    }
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
    use super::super::store::{AwayChats, RunShape};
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
        let mut with_folder = host(true);
        with_folder.data_volume = Some("writer-data".into());
        let some = says(
            remove(
                &with_folder,
                &chats(3, &[("Notes", 1)]),
                true,
                &Behind::Own,
            ),
            &[
                "This deletes the volume writer-data for good, with the agent logins and everything it held before this server was set up. The folder of its vault is kept.",
                "2 chats it has not received come back",
                "1 chat in \u{201c}Notes\u{201d} cannot come back: that vault cannot be read in full now.",
            ],
        );
        assert!(!some.contains("the notes"), "{some}");
        let none = chats(0, &[]);
        let mut with_vault = with_folder;
        // a volume the user already had
        with_vault.run_shape = Some(RunShape {
            vault_source: "notes-archive".into(),
            secrets_source: None,
            git_key: None,
            bind: "127.0.0.1".into(),
            port: 8443,
            image: "example.test/writer:1".into(),
        });
        let notes = says(
            remove(&with_vault, &none, true, &Behind::Own),
            &["This deletes the volumes writer-data and notes-archive for good, with the notes in its vault and the agent logins, and with everything they held before this server was set up."],
        );
        assert!(!notes.contains("kept"), "{notes}");
        // what is not shown to be its own is left, and the question says so
        for (behind, part) in [
            (
                Behind::Gone,
                "To delete the volumes writer-data and notes-archive, use Docker.",
            ),
            (Behind::Other, "Another container has the name"),
            (
                Behind::Unknown,
                "To delete it and the volumes writer-data and notes-archive, use Docker.",
            ),
        ] {
            let left = says(
                remove(&with_vault, &none, true, &behind),
                &["nly the entry here is removed", part],
            );
            assert!(!left.contains("for good"), "{left}");
        }
        // the button says what it does
        let yes = remove(&with_vault, &none, true, &Behind::Own).yes;
        assert_eq!(yes, "Remove");
        assert_eq!(forget(&with_vault, &none).yes, "Forget");
        assert_eq!(replace("Studio", "127.0.0.1:8443").yes, "Replace");
        let none_back = says(
            forget(&host(true), &chats(2, &[("Notes", 2)])),
            &[
                "If the server still runs, it is left running.",
                "2 chats in \u{201c}Notes\u{201d}",
            ],
        );
        assert!(!none_back.contains("has not received"), "{none_back}");
    }
}
