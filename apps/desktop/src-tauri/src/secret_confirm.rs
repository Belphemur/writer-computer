//! The native confirmation behind every change that gives something access to a secret (ADR
//! 2026-12-02, second addendum). Plugins run in the same webview as Writer's own UI and can `invoke`
//! any command, so the commands that grant a consumer, replace a value from a card or remember an
//! "Always allow" cannot trust their caller: each asks the person through a native dialog first
//! (`tauri-plugin-dialog`), which a plugin can neither see through nor press. A declined dialog
//! changes nothing. "Allow for this chat" (the exact secrets, any code, until the chat ends) asks
//! like "Always allow" does ([`approve_for_chat`]). "Allow once" stays in the card (a one-shot
//! ticket for exactly the call shown reveals nothing by itself), and the spec's residual-risk
//! section says a trusted plugin can still press it.
//!
//! Tauri-free: the dialog is the [`Confirm`] seam, a fake in the tests; the Tauri half is
//! `commands::confirm`. The messages name the secret and the consumer, never a value.

use crate::plugin_secrets::PluginSecrets;
use crate::secret_consumers::Consumer;

/// Asks the person; `true` only when they pressed the confirming button, which says `yes`: what it
/// does ("Remove"), or [`ALLOW`] for a permission.
pub trait Confirm: Send + Sync {
    fn confirm(&self, title: &str, message: &str, yes: &str) -> bool;
}

/// The confirming button of a dialog that gives something a permission.
pub const ALLOW: &str = "Allow";

/// What a declined dialog answers: nothing was written.
pub const DECLINED: &str = "EPERM: not confirmed in the dialog; nothing was changed";

/// What an approval answers when the secret store or the native dialog is not there (the app has
/// neither yet, or the feature stopped): nothing was saved, and the card says so as it is.
pub const UNAVAILABLE: &str = "Approvals are not available right now";

/// The confirmation of a lasting answer on a host (ADR 2026-12-31, section 4): it has no window, and
/// no plugin that could press a button. The user's own answer in the chat's room, or on a paired
/// desktop that asked in its native dialog first, is the yes. Used only where such an answer is
/// carried out; on the desktop itself every lasting answer asks in the dialog.
pub struct AnsweredByUser;

impl Confirm for AnsweredByUser {
    fn confirm(&self, _: &str, _: &str, _: &str) -> bool {
        true
    }
}

const TITLE: &str = "Writer secrets";

fn ask(confirm: &dyn Confirm, message: String) -> Result<(), String> {
    ask_to(confirm, ALLOW, message)
}

/// [`ask`] with a confirming button that says what it does.
fn ask_to(confirm: &dyn Confirm, yes: &str, message: String) -> Result<(), String> {
    if confirm.confirm(TITLE, &message, yes) {
        Ok(())
    } else {
        Err(DECLINED.into())
    }
}

/// Settings > Secrets toggle. Turning a consumer ON asks; turning it off never does.
pub fn set_access(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    consumer: &Consumer,
    on: bool,
) -> Result<(), String> {
    if on {
        // the toggle grants every project of a consumer that is scoped by project, and says so
        // (and an all-projects grant that is already on has nothing left to ask)
        let entry = store.list_entries()?.into_iter().find(|e| e.id == id);
        let already = entry
            .as_ref()
            .is_some_and(|e| e.consumers.iter().any(|c| c == consumer.id));
        let scoped = entry.is_some_and(|e| e.agent_projects.is_some());
        if already && !scoped {
            return Ok(());
        }
        let every = if consumer.scoped_by_project {
            " in every project"
        } else {
            ""
        };
        ask(
            confirm,
            format!("Let {} use the secret \"{id}\"{every}?", consumer.label),
        )?;
    }
    store.set_access(id, consumer, on)
}

/// The folder name of a project path: what a dialog and the entry window say, never the whole
/// path.
pub(crate) fn folder_of(project: &str) -> String {
    std::path::Path::new(project)
        .file_name()
        .map_or_else(|| project.to_string(), |n| n.to_string_lossy().into_owned())
}

/// " in \"<folder>\"" for a grant limited to a project, else nothing: every project.
fn in_project(project: Option<&str>) -> String {
    project.map_or_else(String::new, |p| format!(" in \"{}\"", folder_of(p)))
}

/// The "Save" or "Replace" of a request card or the entry window: the value goes to the store,
/// granted to `consumer` only, for `project` when it is a chat's. `true` when a stored value was
/// replaced.
pub fn save_from_card(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    value: &str,
    consumer: &Consumer,
    project: Option<&str>,
) -> Result<bool, String> {
    let existed = store.list_ids()?.iter().any(|i| i == id);
    let scope = in_project(project);
    ask(
        confirm,
        if existed {
            format!(
                "Replace the stored value of \"{id}\" and let {} use it{scope}? Other readers of it lose access.",
                consumer.label
            )
        } else {
            format!("Save \"{id}\" and let {} use it{scope}?", consumer.label)
        },
    )?;
    store.user_save_granted(id, value, consumer, project)?;
    Ok(existed)
}

/// An import that replaces the values of `names`: they cannot be brought back. One that replaces
/// none has nothing to ask.
pub fn replace_values(confirm: &dyn Confirm, names: &[String]) -> Result<(), String> {
    let message = match names {
        [] => return Ok(()),
        [one] => format!("Replace the value of {}?", quoted(one)),
        more => format!("Replace the values of {} secrets?", more.len()),
    };
    ask_to(confirm, "Replace", message)
}

/// Secrets that go to the paired server `(its name, its address)`, as two can have one name: `count`
/// of them, of which `replaced` have a value there. Always asked: its agent may use them, a new one in
/// every project, a replaced one where it could before and for the chats that wait for it
/// (`plugin_secrets::ImportFor::Agent`).
pub fn send_to_server(
    confirm: &dyn Confirm,
    (server, address): (&str, &str),
    count: usize,
    replaced: usize,
) -> Result<(), String> {
    let (secrets, them) = match count {
        1 => ("1 secret".to_string(), "it"),
        n => (format!("{n} secrets"), "them"),
    };
    let reach = match count - replaced {
        0 => them.to_string(),
        _ if replaced == 0 => format!("{them} in every project"),
        _ => "the new ones in every project".into(),
    };
    let over = match replaced {
        0 => String::new(),
        1 => " 1 is replaced and keeps any project limit; a chat waiting for it can use it too."
            .into(),
        n => format!(
            " {n} are replaced and keep any project limit; a chat waiting for one can use it too."
        ),
    };
    let message = format!(
        "Send {secrets} to {} at {address}? Its agent can use {reach}.{over}",
        quoted(server)
    );
    ask_to(confirm, "Send", message)
}

/// The most names a question lists, and the most characters of one.
const LISTED: usize = 8;
const LISTED_CHARS: usize = 40;

/// `names`, each in quotes and on one line, cut where the list or a name is long.
fn listed(names: &[&str]) -> String {
    let short = |name: &&str| {
        let mut text: String = name.chars().take(LISTED_CHARS).collect();
        if name.chars().nth(LISTED_CHARS).is_some() {
            text.push('…');
        }
        quoted(&text.replace(char::is_control, " "))
    };
    let mut all: Vec<String> = names.iter().take(LISTED).map(short).collect();
    if names.len() > LISTED {
        all.push(format!("and {} more", names.len() - LISTED));
    }
    all.join(", ")
}

/// The MCP servers `names` of `agent` that go to the paired server `(its name, its address)`, with
/// `values` values, in place of those it `had`. `signed_in`: those there that may lose their sign-in,
/// which their agent keeps by their headers too. Always asked: they carry keys.
pub fn send_mcp_servers(
    confirm: &dyn Confirm,
    (server, address): (&str, &str),
    agent: &str,
    (names, values): (&[&str], usize),
    (had, signed_in): (&[&str], &[&str]),
) -> bool {
    let some = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let to = format!("{} at {address}", quoted(server));
    let (yes, message) = match names {
        [] => {
            let what = match had {
                [] => String::new(),
                _ => format!(" Servers: {}", listed(had)),
            };
            (
                "Remove",
                format!("Remove every MCP server of {agent} from {to}?{what}"),
            )
        }
        _ => {
            let with = match values {
                0 => String::new(),
                n => format!(" with {}", some(n, "value")),
            };
            let over = match had {
                [] => "",
                _ => " They replace the ones it has.",
            };
            let can = "The agent there can read the values.";
            let can = if values == 0 {
                String::new()
            } else {
                format!(" {can}")
            };
            let again = match signed_in {
                [] => String::new(),
                _ => format!(
                    " After a changed header, sign in again to: {}.",
                    listed(signed_in)
                ),
            };
            let servers = some(names.len(), "MCP server");
            (
                "Send",
                format!(
                    "Send {servers} of {agent}{with} to {to}?{over}{can}{again} Servers: {}",
                    listed(names)
                ),
            )
        }
    };
    confirm.confirm("Writer servers", &message, yes)
}

/// A new sign-in of `agent` to the MCP server `name` on the paired server `(its name, its address)`,
/// which works with the one it has: its program gives that up before it asks for another.
pub fn sign_in_again(
    confirm: &dyn Confirm,
    (server, address): (&str, &str),
    agent: &str,
    name: &str,
) -> bool {
    let message = format!(
        "{} is connected for {agent} on {} at {address}. Any sign-in it has is lost now, also when you do not finish the new one.",
        listed(&[name]),
        quoted(server)
    );
    confirm.confirm("Writer servers", &message, "Sign in again")
}

/// The "Grant" of a request card for a secret that already exists, for the chat's `project`.
pub fn grant_from_card(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    consumer: &Consumer,
    project: Option<&str>,
) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Let {} use the secret \"{id}\"{}?",
            consumer.label,
            in_project(project)
        ),
    )?;
    store.grant_existing(id, consumer, project)
}

/// Settings' "all projects": widens Agent's use of `id` from some projects to every one.
pub fn widen_agent(store: &PluginSecrets, confirm: &dyn Confirm, id: &str) -> Result<(), String> {
    ask(
        confirm,
        format!("Let the agent use the secret \"{id}\" in every project?"),
    )?;
    store.widen_agent(id)
}

/// "Always allow" of online runs that use no secret in `project` (a folder). A run that uses a
/// secret has no such choice (`NEEDS_SKILL`): refused before any dialog.
pub fn approve_always(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    project: &str,
    names: &[String],
) -> Result<(), String> {
    if !names.is_empty() {
        return Err(crate::plugin_secrets::NEEDS_SKILL.into());
    }
    ask(
        confirm,
        format!(
            "Always allow online Python runs without secrets in \"{}\"?",
            folder_of(project)
        ),
    )?;
    store.approve(project, names)
}

/// The words every approval says about a run's vault writes (`shared/vault-write-copy.json`): the
/// cards read the same file, a test pins the two.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultWriteCopy {
    /// With `{paths}`. (The file also holds the card's words, which only the web reads.)
    pub dialog_clause: String,
}

pub fn vault_write_copy() -> &'static VaultWriteCopy {
    static COPY: std::sync::OnceLock<VaultWriteCopy> = std::sync::OnceLock::new();
    COPY.get_or_init(|| {
        serde_json::from_str(include_str!("../../shared/vault-write-copy.json"))
            .expect("shared/vault-write-copy.json")
    })
}

/// `text` in quotes, with a quote or backslash inside it escaped, so a name cannot close the quotes.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What a run reaches, as a native dialog says it: the secrets it uses and the folders of the home
/// folder it reads, each with its mode (ADR 2026-12-04; the real folder, not a link's name). Empty
/// when it reaches neither. The one wording of the chat dialog and of a skill's Always allow.
pub fn reach(names: &[String], folders: &[crate::pysandbox::grants::Folder]) -> Vec<String> {
    let mut what = Vec::new();
    if !names.is_empty() {
        let names: Vec<String> = names.iter().map(|n| quoted(n)).collect();
        what.push(format!("use {}", names.join(", ")));
    }
    use crate::pysandbox::grants::{is_whole_vault, root_of, vault_copy, Mode, Root};
    // a run that reads the whole vault and can send data out says so, in its own words
    let (whole, folders): (Vec<&crate::pysandbox::grants::Folder>, Vec<_>) =
        folders.iter().partition(|f| is_whole_vault(f));
    if !whole.is_empty() {
        what.push(vault_copy().whole_vault_dialog.clone());
    }
    let (vault, home): (Vec<&crate::pysandbox::grants::Folder>, Vec<_>) = folders
        .into_iter()
        .partition(|f| root_of(&f.folder) == Root::Vault);
    if !home.is_empty() {
        let described: Vec<String> = home.iter().map(|f| quoted(&f.describe())).collect();
        what.push(format!(
            "reach the folders {} (keys included)",
            described.join(", ")
        ));
    }
    // a run's writes to the vault (ADR 2026-12-10) get their own clause: the dialog says it plainly
    let writes: Vec<String> = vault
        .iter()
        .filter(|f| f.mode == Mode::ReadWrite)
        .map(|f| {
            quoted(
                f.folder
                    .strip_prefix(crate::pysandbox::grants::VAULT_PREFIX)
                    .unwrap_or(&f.folder),
            )
        })
        .collect();
    if !writes.is_empty() {
        what.push(
            vault_write_copy()
                .dialog_clause
                .replace("{paths}", &writes.join(", ")),
        );
    }
    what
}

/// "Allow for this chat" of a run's secrets (ADR 2026-12-02, addendum D7): later runs that name
/// exactly these secrets go ahead with no card, whatever code they hold, until the chat ends. It
/// widens what one press allows beyond the call the card showed, so it is confirmed natively,
/// naming the secrets and the chat. Nothing is stored: the allowance lives in the session.
pub fn approve_for_chat(
    confirm: &dyn Confirm,
    names: &[String],
    folders: &[crate::pysandbox::grants::Folder],
    online: bool,
) -> Result<(), String> {
    let what = reach(names, folders);
    // the network is part of what the allowance covers (a run of folders offline never covers it online)
    let net = if online { ", with the network" } else { "" };
    ask(
        confirm,
        format!(
            "Let the agent {} in every Python run of this chat, with any code{net}, until the chat ends?",
            what.join(" and ")
        ),
    )
}

/// The rules a shell card's "Always allow" or "For this chat" saves, as a dialog lists them (the
/// rule text is what is being allowed; it is never logged).
fn rule_list(rules: &[String]) -> String {
    rules
        .iter()
        .map(|r| format!("  {r}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// "Always allow" of shell rules in `project` (a folder): later commands they cover run with no
/// card, in every chat of the project, until the rule is removed in Settings. Confirmed natively
/// (a plugin can reach the command that saves it), naming the rules, then written to the store.
pub fn approve_shell_always(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    project: &str,
    rules: &[String],
) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Always allow the agent to run commands that match these in \"{}\"?\n{}",
            folder_of(project),
            rule_list(rules)
        ),
    )?;
    store.shell_rules_allow(project, rules)
}

/// "Always allow" of the rules of any other tool in `project`, where Writer keeps them (a server).
pub fn approve_tools_always(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    project: &str,
    rules: &[String],
) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Always allow the agent to use tools as these rules say in \"{}\"?\n{}",
            folder_of(project),
            rule_list(rules)
        ),
    )?;
    store.tool_rules_allow(project, rules)
}

/// "For this chat" of shell rules: commands they cover run with no card until the chat ends.
/// Nothing is stored: the chat keeps them.
pub fn approve_shell_for_chat(confirm: &dyn Confirm, rules: &[String]) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Let the agent run commands that match these in this chat, until the chat ends?\n{}",
            rule_list(rules)
        ),
    )
}

/// The two choices a user makes about a folder of the home folder (ADR 2026-12-04, addendum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderChoice {
    /// Scripts may write in it, beyond Writer's own list of caches.
    Write,
    /// Scripts may open unix sockets inside it.
    Sockets,
}

/// What the user is told before a folder choice is saved: read-only is usually enough, and what the
/// choice allows. The words of the one dialog, whichever card or Settings page asked.
fn folder_choice_message(choice: FolderChoice, folder: &str) -> String {
    match choice {
        FolderChoice::Write => format!(
            "Allow scripts to write in \"{folder}\"? Read-only is usually enough. A script that can write there can change files that other programs read or run, such as settings and tools. It stays allowed until you remove it in Settings > Agent > Folders."
        ),
        FolderChoice::Sockets => format!(
            "Allow scripts to use unix sockets in \"{folder}\"? A script that reaches a socket there can control whatever listens on it, such as a container engine or an agent that holds keys. It stays allowed until you remove it in Settings > Agent > Folders."
        ),
    }
}

/// "Allow writing here" / "Allow sockets" on a card, in the New skill form or in Settings: confirmed
/// in the native dialog (the agent and plugins can't press it) and saved in the Keychain document.
/// `folder` is the REAL folder as a card shows it (`~/a/b`); it must pass the same lexical rules as
/// any grant, so nothing on the deny list can be added. Nothing is written when declined.
pub fn allow_folder(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    choice: FolderChoice,
    folder: &str,
) -> Result<(), String> {
    let line =
        crate::pysandbox::grants::parse_line(folder).map_err(|why| format!("EINVAL: {why}"))?;
    // the write and socket lists are of the home folder: a vault line never lands on them
    if line.root() != crate::pysandbox::grants::Root::Home {
        return Err(format!(
            "EINVAL: {folder} is not a folder of the home folder, like ~/.aws"
        ));
    }
    ask(confirm, folder_choice_message(choice, &line.rel))?;
    store.folder_choices_edit(|c| match choice {
        FolderChoice::Write => c.writable.push(line.rel.clone()),
        FolderChoice::Sockets => c.sockets.push(line.rel.clone()),
    })
}

/// Settings' Remove: forgets a choice. Turning something off never asks (as `set_access` does not).
pub fn forget_folder(
    store: &PluginSecrets,
    choice: FolderChoice,
    folder: &str,
) -> Result<(), String> {
    store.folder_choices_edit(|c| {
        let list = match choice {
            FolderChoice::Write => &mut c.writable,
            FolderChoice::Sockets => &mut c.sockets,
        };
        list.retain(|f| f != folder);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::MemoryBackend;
    use parking_lot::Mutex;

    /// Answers every dialog the same way and remembers what it was asked.
    struct Fake {
        yes: bool,
        asked: Mutex<Vec<String>>,
    }

    impl Confirm for Fake {
        fn confirm(&self, _: &str, message: &str, _: &str) -> bool {
            self.asked.lock().push(message.to_string());
            self.yes
        }
    }

    fn fake(yes: bool) -> Fake {
        Fake {
            yes,
            asked: Mutex::default(),
        }
    }

    const VALUE: &str = "typed-12345678";

    fn agent() -> &'static Consumer {
        &crate::pysandbox::secrets::CONSUMER
    }

    fn store() -> (PluginSecrets, MemoryBackend) {
        let kc = MemoryBackend::default();
        let s = PluginSecrets::new(Box::new(kc.clone()));
        s.user_set("JIRA_TOKEN", "first-value-1234").unwrap();
        (s, kc)
    }

    /// The whole document in the keychain, to prove a declined dialog wrote nothing.
    fn doc(kc: &MemoryBackend) -> String {
        kc.documents().concat()
    }

    #[test]
    fn a_declined_dialog_changes_nothing_for_every_command() {
        let (s, kc) = store();
        let before = doc(&kc);
        let no = fake(false);
        // a grant (the Settings toggle, and the card's Grant)
        assert_eq!(
            set_access(&s, &no, "JIRA_TOKEN", agent(), true).unwrap_err(),
            DECLINED
        );
        assert_eq!(
            grant_from_card(&s, &no, "JIRA_TOKEN", agent(), Some("/vault/P")).unwrap_err(),
            DECLINED
        );
        // a replace (and a new save) from a card
        assert_eq!(
            save_from_card(&s, &no, "JIRA_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap_err(),
            DECLINED
        );
        assert_eq!(
            save_from_card(&s, &no, "NEW_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap_err(),
            DECLINED
        );
        // an Always allow
        assert_eq!(
            approve_always(&s, &no, "/vault/P", &[]).unwrap_err(),
            DECLINED
        );
        assert_eq!(widen_agent(&s, &no, "JIRA_TOKEN").unwrap_err(), DECLINED);
        // an Allow for this chat
        assert_eq!(
            approve_for_chat(&no, &["JIRA_TOKEN".into()], &[], true).unwrap_err(),
            DECLINED
        );
        assert_eq!(doc(&kc), before, "nothing was written");
        assert!(!s.approved("/vault/P", &[]).unwrap());
        assert!(s.names_granted("agent").unwrap().is_empty());
        assert_eq!(no.asked.lock().len(), 7, "each one asked");
    }

    #[test]
    fn allow_for_this_chat_names_every_secret_and_the_chat() {
        let yes = fake(true);
        approve_for_chat(&yes, &["A_TOKEN".into(), "B_TOKEN".into()], &[], true).unwrap();
        let asked = yes.asked.lock();
        assert!(
            asked[0].contains("\"A_TOKEN\", \"B_TOKEN\""),
            "{}",
            asked[0]
        );
        assert!(asked[0].contains("this chat"), "{}", asked[0]);
        assert!(asked[0].contains("with the network"), "{}", asked[0]);
    }

    /// The cards and the dialogs say one thing about vault writes: the shared file holds the words
    /// the web reads, and the dialog's clause names its paths.
    #[test]
    fn the_vault_write_words_are_one_shared_file() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../shared/vault-write-copy.json")).unwrap();
        for key in ["title", "allows", "dialogClause", "cardTitle"] {
            assert!(raw[key].as_str().is_some_and(|t| !t.is_empty()), "{key}");
        }
        assert_eq!(raw["title"], "Writes to the vault");
        assert!(vault_write_copy().dialog_clause.contains("{paths}"));
    }

    #[test]
    fn the_vault_row_prefix_is_the_shared_one() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../shared/vault-write-copy.json")).unwrap();
        assert_eq!(raw["rowPrefix"], crate::pysandbox::grants::VAULT_PREFIX);
    }

    #[test]
    fn an_import_asks_only_about_what_it_replaces() {
        let (no, yes) = (fake(false), fake(true));
        replace_values(&no, &[]).unwrap();
        assert!(no.asked.lock().is_empty());
        assert_eq!(replace_values(&no, &["A".into()]).unwrap_err(), DECLINED);
        replace_values(&yes, &["A".into(), "B".into()]).unwrap();
        assert_eq!(no.asked.lock()[0], "Replace the value of \"A\"?");
        assert_eq!(yes.asked.lock()[0], "Replace the values of 2 secrets?");
    }

    #[test]
    fn sending_to_a_server_is_always_asked_and_says_what_its_agent_gets() {
        let (no, yes) = (fake(false), fake(true));
        let to = ("Box", "box:8443");
        assert_eq!(send_to_server(&no, to, 1, 0).unwrap_err(), DECLINED);
        send_to_server(&yes, ("Home \"x\"", "10.0.0.2:1"), 4, 2).unwrap();
        send_to_server(&yes, to, 1, 1).unwrap();
        send_to_server(&yes, to, 3, 3).unwrap();
        assert_eq!(
            no.asked.lock()[0],
            "Send 1 secret to \"Box\" at box:8443? Its agent can use it in every project."
        );
        assert_eq!(
            *yes.asked.lock(),
            [
                r#"Send 4 secrets to "Home \"x\"" at 10.0.0.2:1? Its agent can use the new ones in every project. 2 are replaced and keep any project limit; a chat waiting for one can use it too."#,
                "Send 1 secret to \"Box\" at box:8443? Its agent can use it. 1 is replaced and keeps any project limit; a chat waiting for it can use it too.",
                "Send 3 secrets to \"Box\" at box:8443? Its agent can use them. 3 are replaced and keep any project limit; a chat waiting for one can use it too."
            ]
        );
    }

    /// Which agent and which servers: two agents of one server, or two servers of one name, are told
    /// apart before anything is sent or removed.
    #[test]
    fn sending_mcp_servers_names_the_agent_and_each_server() {
        let yes = fake(true);
        let to = ("Box", "box:8443");
        let ask = |agent: &str, names: &[&str], values: usize, had: &[&str]| {
            assert!(send_mcp_servers(
                &yes,
                to,
                agent,
                (names, values),
                (had, &[])
            ));
            yes.asked.lock().pop().unwrap()
        };
        assert_eq!(
            ask("Claude Code", &["notes"], 1, &[]),
            r#"Send 1 MCP server of Claude Code with 1 value to "Box" at box:8443? The agent there can read the values. Servers: "notes""#
        );
        assert_eq!(
            ask("OpenCode", &["a\n\"b"], 0, &["old"]),
            r#"Send 1 MCP server of OpenCode to "Box" at box:8443? They replace the ones it has. Servers: "a \"b""#
        );
        assert_eq!(
            ask("OpenCode", &[], 0, &["old", "older"]),
            r#"Remove every MCP server of OpenCode from "Box" at box:8443? Servers: "old", "older""#
        );
        let long = "n".repeat(LISTED_CHARS + 1);
        let many = ask("Claude Code", &[long.as_str(); LISTED + 3], 0, &[]);
        assert!(many.ends_with(", and 3 more"), "{many}");
        assert!(!many.contains(&long));
        assert!(send_mcp_servers(
            &yes,
            to,
            "Claude Code",
            (&["a", "b"], 2),
            (&["a", "b"], &["b"])
        ));
        assert!(yes.asked.lock()[0].contains(
            r#"can read the values. After a changed header, sign in again to: "b". Servers: "a", "b""#
        ));
        let no = fake(false);
        assert!(!send_mcp_servers(
            &no,
            to,
            "OpenCode",
            (&["a"], 0),
            (&[], &[])
        ));
    }

    #[test]
    fn signing_in_again_says_what_is_lost() {
        let (yes, no) = (fake(true), fake(false));
        let to = ("Box", "box:8443");
        assert!(sign_in_again(&yes, to, "Claude Code", "a\n\"b"));
        assert_eq!(
            yes.asked.lock()[0],
            r#""a \"b" is connected for Claude Code on "Box" at box:8443. Any sign-in it has is lost now, also when you do not finish the new one."#
        );
        assert!(!sign_in_again(&no, to, "Claude Code", "a"));
    }

    #[test]
    fn a_quote_in_a_name_cannot_close_the_dialogs_quotes() {
        assert_eq!(quoted(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn allow_for_this_chat_names_each_folder_with_its_mode_and_the_network() {
        use crate::pysandbox::grants::{Folder, Mode};
        let row = |folder: &str, mode| Folder {
            folder: folder.into(),
            declared: Some("~/alias".into()),
            mode,
            write_pending: false,
            sockets: false,
            has_socket: false,
            hidden: vec![],
            login_tokens: vec![],
        };
        let yes = fake(true);
        let rows = [
            row("~/.aws", Mode::Read),
            row("~/.aws/sso/cache", Mode::ReadWrite),
        ];
        approve_for_chat(&yes, &["A_TOKEN".into()], &rows, false).unwrap();
        approve_for_chat(&yes, &[], &rows[..1], true).unwrap();
        approve_for_chat(
            &yes,
            &[],
            &[
                row("vault:Reports/", Mode::ReadWrite),
                row("vault:Notes/a.md", Mode::ReadWrite),
            ],
            false,
        )
        .unwrap();
        let asked = yes.asked.lock();
        // the real folders with their modes, the secrets too, and no network offline
        assert!(asked[0].contains("\"A_TOKEN\""), "{}", asked[0]);
        assert!(asked[0].contains("\"~/.aws (read-only)\""), "{}", asked[0]);
        assert!(
            asked[0].contains("\"~/.aws/sso/cache (read and write)\""),
            "{}",
            asked[0]
        );
        assert!(asked[0].contains("keys included"), "{}", asked[0]);
        assert!(!asked[0].contains("network"), "{}", asked[0]);
        assert!(
            !asked[0].contains("alias"),
            "the real folder is what is allowed"
        );
        // a vault write names its paths in a clause of its own
        assert!(
            asked[2].contains("WRITE to your vault in \"Reports/\", \"Notes/a.md\""),
            "{}",
            asked[2]
        );
        assert!(!asked[2].contains("keys included"), "{}", asked[2]);
        // online says so; folders alone name no secret
        assert!(asked[1].contains("with the network"), "{}", asked[1]);
        assert!(!asked[1].contains("use \""), "{}", asked[1]);
    }

    #[test]
    fn a_confirmed_dialog_does_the_change_and_names_the_secret_and_the_consumer() {
        let (s, _) = store();
        let yes = fake(true);
        set_access(&s, &yes, "JIRA_TOKEN", agent(), true).unwrap();
        assert_eq!(s.names_granted("agent").unwrap(), ["JIRA_TOKEN"]);
        assert!(save_from_card(&s, &yes, "JIRA_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap());
        assert!(!save_from_card(&s, &yes, "NEW_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap());
        approve_always(&s, &yes, "/vault/P", &[]).unwrap();
        assert!(s.approved("/vault/P", &[]).unwrap());
        let asked = yes.asked.lock().join("\n");
        assert!(asked.contains("Agent") && asked.contains("JIRA_TOKEN") && asked.contains("\"P\""));
        assert!(
            !asked.contains(VALUE) && !asked.contains("first-value"),
            "no value in a dialog"
        );
        // turning a consumer off never asks
        let no = fake(false);
        set_access(&s, &no, "JIRA_TOKEN", agent(), false).unwrap();
        assert!(no.asked.lock().is_empty());
    }

    /// A card's Replace leaves the value to the agent alone: a plugin that created the name first
    /// (it cannot, but a plugin-granted lower-case-free name can exist from an older Writer) or a
    /// consumer the user had switched on cannot read what was just typed.
    #[test]
    fn a_value_typed_into_a_card_is_not_readable_by_plugins() {
        let (s, _) = store();
        s.set_access(
            "JIRA_TOKEN",
            &crate::secret_consumers::Consumer {
                id: crate::secret_consumers::PLUGINS,
                label: "Plugins",
                check: crate::secret_consumers::any_secret,
                scoped_by_project: false,
            },
            true,
        )
        .unwrap();
        assert!(s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        save_from_card(&s, &fake(true), "JIRA_TOKEN", VALUE, agent(), None).unwrap();
        assert!(!s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        assert_eq!(s.load_granted("agent").unwrap()["JIRA_TOKEN"], VALUE);
    }

    /// ADR 2026-12-02, addendum 3, point 2: a run that uses a secret has no "Always allow": no
    /// dialog is shown and nothing is written.
    #[test]
    fn always_allow_for_a_secret_is_refused_before_any_dialog() {
        let (s, kc) = store();
        let before = doc(&kc);
        let yes = fake(true);
        assert_eq!(
            approve_always(&s, &yes, "/vault/P", &["JIRA_TOKEN".into()]).unwrap_err(),
            crate::plugin_secrets::NEEDS_SKILL
        );
        assert!(yes.asked.lock().is_empty());
        assert_eq!(doc(&kc), before);
    }

    /// Point 7: the dialogs of a card say the project, and what they write is for it only.
    #[test]
    fn a_card_dialog_names_the_project_and_the_grant_is_for_it_only() {
        let (s, _) = store();
        let yes = fake(true);
        grant_from_card(&s, &yes, "JIRA_TOKEN", agent(), Some("/vault/Work")).unwrap();
        assert!(yes.asked.lock()[0].contains("\"Work\""));
        let names = ["JIRA_TOKEN".to_string()];
        assert!(s
            .values_for(agent(), Some("/vault/Work"), &names)
            .unwrap()
            .refused
            .is_empty());
        assert_eq!(
            s.values_for(agent(), Some("/vault/Home"), &names)
                .unwrap()
                .refused,
            ["JIRA_TOKEN"]
        );
        // widening asks, and then covers every project
        widen_agent(&s, &yes, "JIRA_TOKEN").unwrap();
        assert!(yes.asked.lock()[1].contains("every project"));
        assert!(s
            .values_for(agent(), Some("/vault/Home"), &names)
            .unwrap()
            .refused
            .is_empty());
    }

    /// Settings' toggle on a grant limited to a project widens it to every project, so the dialog
    /// says so; an all-projects grant that is already on is a no-op without a dialog.
    #[test]
    fn the_toggle_on_a_scoped_grant_says_every_project_and_an_unscoped_one_is_a_no_op() {
        let (s, _) = store();
        s.grant_existing("JIRA_TOKEN", agent(), Some("/vault/Work"))
            .unwrap();
        let d = fake(true);
        set_access(&s, &d, "JIRA_TOKEN", agent(), true).unwrap();
        assert_eq!(
            *d.asked.lock(),
            ["Let Agent use the secret \"JIRA_TOKEN\" in every project?"]
        );
        assert_eq!(s.list_entries().unwrap()[0].agent_projects, None);
        // on again for every project: nothing to ask, nothing changes
        let d = fake(false);
        set_access(&s, &d, "JIRA_TOKEN", agent(), true).unwrap();
        assert!(d.asked.lock().is_empty());
        // declined, the scope stays
        let (s, _) = store();
        s.grant_existing("JIRA_TOKEN", agent(), Some("/vault/Work"))
            .unwrap();
        assert!(set_access(&s, &fake(false), "JIRA_TOKEN", agent(), true).is_err());
        assert_eq!(
            s.list_entries().unwrap()[0].agent_projects,
            Some(vec!["/vault/Work".to_string()])
        );
    }

    /// The shell rules are confirmed natively, with the rule text; a declined dialog stores nothing.
    #[test]
    fn shell_rules_are_confirmed_with_their_text_and_a_decline_stores_nothing() {
        let (s, kc) = store();
        let rules = vec!["git push:*".to_string()];
        let before = doc(&kc);
        let no = fake(false);
        assert_eq!(
            approve_shell_always(&s, &no, "/v/P", &rules).unwrap_err(),
            DECLINED
        );
        assert_eq!(approve_shell_for_chat(&no, &rules).unwrap_err(), DECLINED);
        assert_eq!(doc(&kc), before);
        assert!(s.shell_rules("/v/P").unwrap().is_empty());
        let yes = fake(true);
        approve_shell_always(&s, &yes, "/v/P", &rules).unwrap();
        assert_eq!(s.shell_rules("/v/P").unwrap(), rules);
        let asked = yes.asked.lock();
        assert!(asked[0].contains("git push:*") && asked[0].contains("\"P\""));
        assert!(!asked[0].contains("/v/"), "the folder's name, not its path");
    }

    #[test]
    fn a_folder_choice_is_confirmed_saved_and_forgotten_and_never_for_a_denied_folder() {
        let (s, _) = store();
        let no = fake(false);
        assert_eq!(
            allow_folder(&s, &no, FolderChoice::Write, "~/plain").unwrap_err(),
            DECLINED
        );
        assert!(s.folder_choices().unwrap().writable.is_empty());
        let yes = fake(true);
        allow_folder(&s, &yes, FolderChoice::Write, "~/plain").unwrap();
        allow_folder(&s, &yes, FolderChoice::Write, "~/plain").unwrap();
        allow_folder(&s, &yes, FolderChoice::Sockets, "~/.docker").unwrap();
        let c = s.folder_choices().unwrap();
        assert_eq!(c.writable, ["~/plain"], "once, sorted");
        assert_eq!(c.sockets, ["~/.docker"]);
        // the dialog says read-only is usually enough, and what the choice allows
        let asked = yes.asked.lock().clone();
        assert!(
            asked[0].contains("Read-only is usually enough"),
            "{}",
            asked[0]
        );
        assert!(asked[0].contains("change files that other programs read or run"));
        assert!(
            asked[2].contains("control whatever listens"),
            "{}",
            asked[2]
        );
        // nothing on the deny list, and no path that is not under the home folder, can be added
        for bad in [
            "~/.ssh",
            "~/.gnupg/x",
            "/etc",
            "~",
            "~/a/../.ssh",
            "~/.\u{17f}sh",
            "Reports",
            "Reports rw",
            "vault:Reports/",
            // the chat's saved tool results are read by its runs only, never a standing choice
            "~/.claude/projects/-Users-u-V/0b5f4c1e-6e7b-4c1a-9d2e-3f4a5b6c7d8e/tool-results",
        ] {
            for choice in [FolderChoice::Write, FolderChoice::Sockets] {
                assert!(allow_folder(&s, &yes, choice, bad).is_err(), "{bad}");
            }
        }
        assert_eq!(s.folder_choices().unwrap(), c, "nothing else was written");
        // Remove never asks
        let before = no.asked.lock().len();
        forget_folder(&s, FolderChoice::Write, "~/plain").unwrap();
        forget_folder(&s, FolderChoice::Sockets, "~/.docker").unwrap();
        assert!(s.folder_choices().unwrap().writable.is_empty());
        assert!(s.folder_choices().unwrap().sockets.is_empty());
        assert_eq!(no.asked.lock().len(), before);
    }
}
