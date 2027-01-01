//! What Writer checks and pins before it lets a git run be vouched for (`vouch.rs`, ADR 2026-11-18
//! addendum 2026-12-03). The vouch answers a request from anything under the git child, so
//! everything that can make git start an arbitrary program, or send the login somewhere else,
//! is closed or refused here, on helper-carrying calls only:
//!
//! * **environment** ([`scrub`]): every `GIT_*` variable Writer does not set itself (`GIT_EXEC_PATH`
//!   finds a fake `git-remote-https`, `GIT_ASKPASS`, `GIT_SSL_*`, `GIT_PROXY_COMMAND`, `GIT_DIR`,
//!   `GIT_CONFIG_*`...), the ssh askpass, TLS trust and proxy variables, and the loader's
//!   preload variables are removed; `GIT_ALLOW_PROTOCOL=https` keeps `ext::`, remote helpers
//!   (`evil::https://...`, `remote.<n>.vcs`) and `file`/`ssh` out;
//! * **pins** ([`PINS`]): `core.hooksPath=/dev/null`, no `core.askPass`, no `core.fsmonitor`, no
//!   `core.alternateRefsCommand`, no automatic `gc` or maintenance (they start programs and hooks),
//!   no signing of pushes, no submodule recursion. They touch only the transport calls: the commit
//!   signing of the gix path (`signing.rs`) is not affected;
//! * **config** ([`refusal_from`]): the effective configuration is asked of git itself, through the
//!   same hardened command (`git config --list --show-scope --show-origin -z`: scrubbed environment,
//!   same pins, same cwd, so it is what the vouched call will read), and Writer does not vouch
//!   when it holds a key that runs a program or redirects the request. Keys that can run
//!   a program (`hook.<name>.command`, `protocol.*`, `remote.<name>.vcs`, `lfs.customtransfer.*`,
//!   `lfs.standalonetransferagent`, `lfs.extension.*`, `url.<base>.insteadOf` and `pushInsteadOf` to
//!   a remote helper, a `<name>::` target) refuse from ANY scope, for helper-carrying calls only: a
//!   call without a helper (a remote whose effective URL is not https) carries no nonce and no
//!   socket, and is the user's own business. Keys that can only intercept the HTTPS
//!   request (`http.*proxy`, `sslVerify=false`, `sslCAInfo`, `sslCAPath`, `curloptResolve`,
//!   `sslBackend`, `remote.<name>.proxy`) and a url-scoped `credential.*.helper` refuse only from
//!   the repository's own config (the local and worktree scopes: the vault, which an agent's shell
//!   can write); the user's global and system files may hold them (a corporate proxy or CA).
//!   Decided in auto mode, review (ADR addendum). The key is named in the answer by its section and
//!   key only, never its subsection (a URL there could hold a credential).
//!
//! **A headless host** ([`super::location::served`]) hardens every call, a login or not: its git gets an
//! environment of its own (`transport::Exec::host_git`), and the same pins and refusals.
//!
//! Not covered: a same-user shell that replaces a binary Writer runs (a `git` in a user-writable
//! directory on the `PATH` Writer resolves) or attaches a debugger to Writer; that is the shell
//! gate's job (ADR 2026-12-02, D5/D6).

use std::path::{Path, PathBuf};
use std::process::Command;

/// `-c` pins on every helper-carrying git call.
pub const PINS: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.askPass=",
    "core.fsmonitor=false",
    "core.alternateRefsCommand=",
    "maintenance.auto=false",
    "gc.auto=0",
    "push.gpgSign=false",
    "submodule.recurse=false",
    "fetch.recurseSubmodules=false",
    "push.recurseSubmodules=no",
];

/// What a headless host adds: the `ssh` of a call is Writer's, given by the environment
/// (`ssh::Session`), and no config names another. On a desktop that is the user's own setup.
pub const HOST_PINS: [&str; 2] = ["-c", "core.sshCommand="];

/// [`PINS`] as git's arguments.
pub fn pin_args() -> impl Iterator<Item = &'static str> {
    PINS.iter().flat_map(|pin| ["-c", *pin])
}

/// The vaults of tests whose remote is a bare repository on this disk. Production has no such thing:
/// a host refuses every `file://` URL ([`super::remote_url::RemoteUrl::for_server`]).
#[cfg(test)]
static FILE_REMOTES: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn allow_file_remotes(root: &Path) {
    FILE_REMOTES.lock().push(root.canonicalize().unwrap());
}

#[cfg(test)]
pub(super) fn file_remotes(root: &Path) -> bool {
    let known = FILE_REMOTES.lock();
    !known.is_empty() && root.canonicalize().is_ok_and(|r| known.contains(&r))
}

/// Variables that are not `GIT_*` and still decide what git runs or trusts.
const SCRUBBED: &[&str] = &[
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
];

fn scrubbed(name: &str) -> bool {
    name.starts_with("GIT_") || name.starts_with("DYLD_") || SCRUBBED.contains(&name)
}

/// May the runner's own extra variable `name` (`Exec::with_env`, which only tests use) reach a
/// helper-carrying git? Never a scrubbed one, except the two a test needs to keep git off the
/// user's own configuration.
pub fn extra_allowed(name: &str) -> bool {
    !scrubbed(name) || (cfg!(test) && matches!(name, "GIT_CONFIG_NOSYSTEM" | "GIT_CONFIG_GLOBAL"))
}

/// What Writer sets last, after everything else: no prompt, https only.
pub fn pin_env(cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https");
}

/// Removes from `cmd` every variable [`scrubbed`] names, inherited or already set. The caller
/// then adds what it allows and ends with [`pin_env`].
pub fn scrub(cmd: &mut Command) {
    for (key, _) in crate::host_env::vars() {
        if key.to_str().is_some_and(scrubbed) {
            cmd.env_remove(&key);
        }
    }
    for name in cmd
        .get_envs()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
    {
        if scrubbed(&name) {
            cmd.env_remove(&name);
        }
    }
}

/// The line Writer shows when it does not vouch.
pub fn refusal_line(key: &str) -> String {
    format!(
        "Writer won't send your Git login: this repository's config runs programs or redirects requests ({key})"
    )
}

/// The refusal for a listing of git's own `config --list --show-scope --show-origin -z`: per
/// entry `scope NUL origin NUL key NL value NUL` (a key without a value has no NL). Entries
/// Writer itself passed on the command line (scope `command`) are not the repository's. A listing
/// that does not parse refuses.
pub fn refusal_from(listing: &[u8], host: bool) -> Option<String> {
    let text = String::from_utf8_lossy(listing);
    let mut fields: Vec<&str> = text.split('\0').collect();
    if fields.last() == Some(&"") {
        fields.pop();
    }
    if !fields.len().is_multiple_of(3) {
        return Some(refusal_line("config unreadable"));
    }
    for entry in fields.chunks(3) {
        let (scope, kv) = (entry[0], entry[2]);
        let local = match scope {
            "local" | "worktree" => true,
            "command" => continue,
            "system" | "global" => false,
            // a scope this code does not know is treated as the repository's
            _ => true,
        };
        let (full, value) = kv.split_once('\n').unwrap_or((kv, ""));
        let (Some(first), Some(last)) = (full.find('.'), full.rfind('.')) else {
            return Some(refusal_line("config unreadable"));
        };
        let name = full[..first].to_ascii_lowercase();
        let key = full[last + 1..].to_ascii_lowercase();
        let sub = (first < last).then(|| &full[first + 1..last]);
        if refuses(&name, sub, &key, value, local) || (host && refuses_on_host(&name, sub, &key)) {
            let shown = if sub.is_some() {
                format!("{name}.*.{key}")
            } else {
                format!("{name}.{key}")
            };
            return Some(refusal_line(&shown));
        }
    }
    None
}

/// A git boolean that is true (a key without a value is true).
fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "true" | "yes" | "on" | "1"
    )
}

/// What names another `ssh`, or another way to a host: on a headless host only, where nobody's setup
/// has a use for it.
fn refuses_on_host(name: &str, sub: Option<&str>, key: &str) -> bool {
    match name {
        "core" => matches!(key, "sshcommand" | "gitproxy"),
        "ssh" => key == "variant",
        "lfs" => sub.is_some_and(|s| {
            let s = s.to_ascii_lowercase();
            s == "ssh" || s.starts_with("ssh.")
        }),
        _ => false,
    }
}

fn refuses(name: &str, sub: Option<&str>, key: &str, value: &str, local: bool) -> bool {
    let sub_is = |prefix: &str| sub.is_some_and(|s| s.to_ascii_lowercase().starts_with(prefix));
    // a program git would start, or a request it would send through one: any scope
    let anywhere = match name {
        "hook" => key == "command",
        "protocol" => key != "version",
        "remote" => key == "vcs",
        "lfs" => {
            key == "standalonetransferagent" || sub_is("customtransfer.") || sub_is("extension.")
        }
        // a rewrite to a remote helper (`ext::`, `evil::https://...`); a rewrite to ssh or http
        // is no program (the protocols are limited to https), and when it applies to the remote
        // itself the call carries no helper at all (`transport::https_remote`)
        "url" => {
            (key == "insteadof" || key == "pushinsteadof") && sub.is_some_and(|b| b.contains("::"))
        }
        _ => false,
    };
    // what only intercepts the HTTPS request: the repository's own file
    let in_repository = local
        && match name {
            "http" => match key {
                "proxy" | "sslcainfo" | "sslcapath" | "curloptresolve" | "sslbackend" => true,
                "sslverify" => !truthy(value),
                _ => false,
            },
            "remote" => key == "proxy",
            "credential" => key == "helper",
            _ => false,
        };
    anywhere || in_repository
}

// ---- the files the check read: a write after it is caught at answer time -------------------------

/// What one file looked like: where it is on the disk and when it last changed. `ctime` moves on
/// every write (a reset `mtime` does not hide one) and an atomic rename over the file changes
/// `ino`. `None` is an absent file: creating it later is a change too.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    ctime: (i64, i64),
    /// The same for the link itself when the path is a symlink.
    link: Option<(u64, i64, i64)>,
}

#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let link = std::fs::symlink_metadata(path).ok()?;
    let meta = std::fs::metadata(path).ok();
    let linked = link
        .file_type()
        .is_symlink()
        .then(|| (link.ino(), link.ctime(), link.ctime_nsec()));
    // a link to nothing, or a file that cannot be read, is still a state of its own
    let m = meta.as_ref().unwrap_or(&link);
    Some(Stamp {
        dev: m.dev(),
        ino: m.ino(),
        size: m.size(),
        ctime: (m.ctime(), m.ctime_nsec()),
        link: linked,
    })
}

#[cfg(not(unix))]
fn stamp(_: &Path) -> Option<Stamp> {
    None
}

/// The state of every configuration file git reads (or would read), recorded around the check
/// and compared again before every answer ([`Watched::unchanged`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Watched(Vec<(PathBuf, Option<Stamp>)>);

impl Watched {
    pub fn record(paths: &[PathBuf]) -> Watched {
        Watched(paths.iter().map(|p| (p.clone(), stamp(p))).collect())
    }

    /// Is every file as it was recorded, an absent one still absent?
    pub fn unchanged(&self) -> bool {
        self.0.iter().all(|(p, then)| stamp(p) == *then)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The files git reads before any is named by its own listing: the user's, the system's and the
/// repository's (`git_paths`: `rev-parse --git-path config` and `config.worktree`). A file that is
/// not there is listed all the same.
pub fn default_files(
    home: Option<&Path>,
    xdg_config_home: Option<&Path>,
    global_override: Option<&Path>,
    no_system: bool,
    git_paths: &[PathBuf],
) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = git_paths.to_vec();
    match global_override {
        Some(g) => files.push(g.to_path_buf()),
        None => {
            if let Some(xdg) = xdg_config_home.filter(|x| x.is_absolute()) {
                files.push(xdg.join("git/config"));
            } else if let Some(h) = home {
                files.push(h.join(".config/git/config"));
            }
            if let Some(h) = home {
                files.push(h.join(".gitconfig"));
            }
        }
    }
    if !no_system {
        files.push(PathBuf::from("/etc/gitconfig"));
    }
    files
}

/// Every file a listing names: each entry's origin and each `include.path` / `includeIf.*.path`
/// target (relative to the file that holds it, `~/` to `home`), present or not.
pub fn config_paths(listing: &[u8], root: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(listing);
    let fields: Vec<&str> = text.split('\0').collect();
    let mut paths = Vec::new();
    for entry in fields.as_chunks::<3>().0 {
        let origin = entry[1].strip_prefix("file:").map(|p| {
            let p = PathBuf::from(p);
            if p.is_absolute() {
                p
            } else {
                root.join(p)
            }
        });
        if let Some(o) = &origin {
            paths.push(o.clone());
        }
        let (key, value) = entry[2].split_once('\n').unwrap_or((entry[2], ""));
        let key = key.to_ascii_lowercase();
        if key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path")) {
            let target = match (value.strip_prefix("~/"), home) {
                (Some(rest), Some(h)) => h.join(rest),
                _ => PathBuf::from(value),
            };
            paths.push(if target.is_absolute() {
                target
            } else {
                origin
                    .as_deref()
                    .and_then(Path::parent)
                    .unwrap_or(root)
                    .join(target)
            });
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
