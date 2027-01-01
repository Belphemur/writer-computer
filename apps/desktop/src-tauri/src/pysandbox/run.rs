//! One run, from the request to the report (module doc in `mod.rs`).

use super::chat_tmp::SecretScan;
use super::grants::{self, Grant, GrantLine, Resolver};
use super::policy::{Layer, Policy, Reads, Sandbox, Wrapped};
use super::stage::{self, Work};
use super::{deps, envs, toolchain, Error, Limits, Request, Settings, Toolchain};
use crate::agent_confinement::Rule;
use crate::features::scope::Spawner;
use crate::process_run::{self, Finished, Keep, RunError, RunOptions};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Everything a run needs from the outside: injected so a test runs with a fake interpreter and a
/// fake sandbox, and the app's settings and environment stay the caller's.
pub struct Context<'a> {
    pub settings: Settings,
    /// Writer's app data folder; this engine owns `python/` in it (cache, environments, runs).
    pub data_dir: PathBuf,
    /// The vault's canonical root: the only place listed files come from.
    pub vault_root: PathBuf,
    /// The user's home folder, where a run's folder grants are looked for (`grants.rs`); `None`
    /// refuses a run that has any.
    pub home: Option<PathBuf>,
    /// The agent's child environment (`agent::env::child_env`: secrets stripped). Only a few
    /// names of it reach a run (`narrow`).
    pub env: Vec<(String, String)>,
    /// Looks a program up (`plugin_env::which`).
    pub find: &'a dyn Fn(&str) -> Option<PathBuf>,
    pub sandbox: &'a dyn Sandbox,
    /// Starts the processes (the app's feature scope, or `Spawner::detached()` for the CLI).
    pub spawner: &'a Spawner,
    pub limits: Limits,
    /// Decides a run that names secrets and reads their values; `None`: such a run is refused.
    pub secrets: Option<&'a dyn super::secrets::Approver>,
    /// The approver also decides this run when it names no secret (an agent's online run: the app's
    /// card, no value). Asked for explicitly, never inferred from the approver or the network; with
    /// no approver such a run is refused.
    pub ask: bool,
    /// Which boot this is ([`super::boot::id`]): run folders are made under it. `None` in a test.
    pub boot: Option<String>,
    /// The layer this vault gets (`Engine::layer_for`, decided once per vault and handed to every
    /// place that reads a line or builds a card): [`Layer::Mounts`] is the 2026-12-10 fallback.
    pub layer: Layer,
    /// Why the vault has none though the sandbox offers one (a vault on another volume, a file
    /// system that cannot clone): the answer names it.
    pub layer_cause: Option<String>,
    /// On a server: what it keeps from its agents. An install does not see it either, the interpreter
    /// is the server's choice (`toolchain::on_server`), and nothing is installed where its network
    /// would reach the secret store ([`NO_INSTALL`]). `None` on the desktop.
    pub server: Option<Rule>,
}

/// Why a server installs no packages: its sandbox is Landlock on a kernel that cannot keep a process
/// from the secret store's bus, and an install has the network.
pub const NO_INSTALL: &str = "this server's sandbox cannot keep an install from its secret store. Its owner can start the container with the security options of Writer's compose file, or update to Linux 6.12 or newer. A script with the standard library only runs";

/// The result of a script that ran.
#[derive(Debug)]
pub struct Report {
    /// `None`: the timeout or a signal ended it.
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub timeout: Duration,
    /// How a longer run is asked for (`Request::timeout_raise`): said when it timed out.
    pub timeout_raise: Option<String>,
    pub duration: Duration,
    pub stdout: String,
    pub stderr: String,
    /// Bytes left out of the middle of the streams.
    pub cut: u64,
    /// The time the dependencies took to install, when this run had to (not for a cached set).
    pub installed: Option<Duration>,
    /// A line for the agent when the run failed on a path outside the vault that it never named
    /// (`PATHS_HINT`): rendered after the output.
    pub hint: Option<&'static str>,
    /// What the copy-back did with the run's changes to the vault (ADR 2026-12-10 and 2026-12-11);
    /// `None` for a run that had no vault to write (the fallback with no ` rw` line).
    pub writes: Option<super::writeback::WriteReport>,
    /// Lines for the agent about the call itself (a vault ` rw` line that was ignored): rendered
    /// after the output.
    pub notes: Vec<String>,
    /// A run with a staged root (`Request::staged_root`) that ended by itself: what the script left
    /// in it. `None` for every other run, and for one that timed out or was stopped.
    pub root: Option<super::layer::RootChanges>,
}

/// Said after a failed run whose error mentions `vault/`: the layout before ADR 2026-12-11.
pub const VAULT_PREFIX_HINT: &str =
    "Scripts now start at the vault root: drop the `vault/` prefix (open(\"Notes/a.md\"), not open(\"vault/Notes/a.md\"))";

/// Does the error name a path that starts with `vault/` (at the start, or after a quote or
/// whitespace), not `my-vault/` or `a/vault/`?
pub(crate) fn names_vault_prefix(stderr: &str) -> bool {
    stderr.match_indices("vault/").any(|(i, _)| {
        stderr[..i]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || c == '\'' || c == '"')
    })
}

/// Said after a failed run that looked for a path of the home folder it was not given.
pub const PATHS_HINT: &str = "Paths outside the vault need `files=`";

/// Said after a failed run that wrote to the machine's temp folder, which no script may use (where
/// the sandbox cannot show the chat's temp folder at `/tmp`: macOS, Landlock).
pub const TMP_HINT: &str =
    "The machine's `/tmp` is closed to scripts: write temp files under `$TMPDIR` (in a chat, the chat's temp folder)";

/// Said when a process of the run could not be ended with it (`process_run`'s sweep), by whether
/// the run had the chat's temp folder.
fn unswept_note(chat_tmp: bool) -> String {
    if chat_tmp {
        "a process of this run could not be stopped and may still change this chat's temp folder"
    } else {
        "a process of this run could not be stopped and may still be running"
    }
    .into()
}

/// Said to a run of a chat whose temp folder was tainted by an earlier run's survivor.
const TAINTED_TMP_NOTE: &str = "this chat's temp folder is not this run's, so its temp is its own: a process of an earlier run could not be stopped";

/// Why a run keeps a temp of its own where the sandbox cannot end every process of a run
/// ([`Sandbox::ends_descendants`]) and nothing sweeps for the rest.
pub(super) const NO_SURVIVOR_GUARD: &str =
    "this machine's sandbox cannot end every process of a run (install bubblewrap)";

/// Did a failed run name the machine's temp folder (`/tmp`, `/private/tmp`, `/var/tmp`) as a path
/// it could not use? Text only.
pub(super) fn missed_the_machine_tmp(stderr: &str) -> bool {
    let said_so = [
        "PermissionError",
        "Operation not permitted",
        "Permission denied",
    ]
    .iter()
    .any(|m| stderr.contains(m));
    said_so
        && super::policy::MACHINE_TMP.iter().any(|t| {
            ['\'', '"', ' ', '\n'].iter().any(|before| {
                stderr.contains(&format!("{before}{t}/"))
                    || stderr.contains(&format!("{before}{t}{before}"))
            })
        })
}

/// The chat's temp folder as this run can have it, by [`fit_reach`]'s rule ([`unfit`]): one that
/// holds a hard link (hidden, `chat_tmp::Room::hard_links`) where the sandbox cannot hide, or a
/// unix socket at the look, is not this run's (nor one with more hard links than a run hides), and the run keeps a temp of its own; the second
/// value is the line the answer says. Like the reach, it is never counted for the unix-socket
/// filter (it is no grant), and a socket placed there after the look is the same known limit.
pub(super) fn fit_tmp(
    sandbox: &dyn Sandbox,
    path: &Path,
    room: &super::chat_tmp::Room,
) -> (Option<super::policy::Tmp>, Option<String>) {
    let why = match unfit(sandbox, !room.hard_links.is_empty(), room.has_socket) {
        _ if room.too_many_links => "it holds more hard links than a run can hide",
        Some(Unfit::CannotHide) => {
            "it holds a hard link this machine's sandbox cannot hide (install bubblewrap)"
        }
        // a process of a run that outlives it (outside the killed group) could write a secret
        // into the folder after the scan, and nothing would say so: shared only where the sandbox
        // ends every process of a run, or the sweep says it could not
        None if !sandbox.ends_descendants() => NO_SURVIVOR_GUARD,
        Some(Unfit::Socket) => "it holds a unix socket",
        None => {
            let hidden = room
                .hard_links
                .iter()
                .map(|path| grants::Hidden {
                    path: path.clone(),
                    dir: false,
                    token: false,
                })
                .collect();
            let path = path.to_path_buf();
            return (Some(super::policy::Tmp { path, hidden }), None);
        }
    };
    (
        None,
        Some(format!(
            "this chat's temp folder is not this run's, so its temp is its own: {why}"
        )),
    )
}

/// The chat's temp folder as this run can have it, and the line the answer says when it cannot:
/// a tainted one is no run's ([`TempRoot::taint`]); the rest is [`fit_tmp`]'s. The one place both
/// looks at the folder (the card's, the run's) decide it.
pub(super) fn tmp_for_run(
    sandbox: &dyn Sandbox,
    tmp: Option<&super::chat_tmp::TempRoot>,
) -> Result<(Option<super::policy::Tmp>, Option<String>), Error> {
    Ok(match tmp {
        // a process of an earlier run could not be ended and may still use the folder: it is no
        // run's any more until the chat ends
        Some(tmp) if tmp.tainted() => (None, Some(TAINTED_TMP_NOTE.into())),
        Some(tmp) => {
            let room = tmp.check_room().map_err(Error::BadFile)?;
            fit_tmp(sandbox, tmp.path(), &room)
        }
        None => (None, None),
    })
}

/// Did a failed run look for a path in the home folder it was not granted? Its stderr says a path
/// is missing or denied and names the user's home folder, or the run's own `HOME` followed by a
/// dot folder (`~/.aws` expanded), or a literal `~/`. Text only: nothing here reads a file.
fn missed_a_home_path(stderr: &str, home: Option<&Path>, run_home: &Path) -> bool {
    let said_so = [
        "No such file or directory",
        "FileNotFoundError",
        "PermissionError",
        "Operation not permitted",
    ]
    .iter()
    .any(|m| stderr.contains(m));
    if !said_so {
        return false;
    }
    let named = |p: &Path| {
        let s = p.to_string_lossy();
        !s.is_empty() && s != "/" && stderr.contains(&*s)
    };
    home.is_some_and(named)
        || stderr.contains(&format!("{}/.", run_home.to_string_lossy()))
        || stderr.contains("'~/")
        || stderr.contains("\"~/")
}

impl Report {
    /// How a run that ran out of time ended: the limit that applied and how to give a longer one,
    /// up to [`super::MAX_TIMEOUT_SECS`] (`Request::timeout_raise`, `timeout=` unless the caller
    /// says), or that it already had the most.
    fn timed_out_line(&self) -> String {
        let secs = self.timeout.as_secs();
        let max = super::MAX_TIMEOUT_SECS;
        let raise = if secs >= max {
            format!("{max} s is the most a run may take")
        } else {
            format!(
                "a script that needs longer gets it from {} (at most {max} s)",
                self.timeout_raise.as_deref().unwrap_or("timeout=")
            )
        };
        format!("timed out after {secs} s and was stopped: {raise}")
    }

    pub fn succeeded(&self) -> bool {
        self.exit == Some(0) && !self.timed_out
    }

    /// The text the agent reads: how it ended, then stdout and stderr when they have anything.
    pub fn render(&self) -> String {
        let how = if self.timed_out {
            self.timed_out_line()
        } else {
            match self.exit {
                Some(code) => format!("exit {code}"),
                None => "stopped by the system (memory or file-size limit)".to_string(),
            }
        };
        let mut out = format!("{how} ({:.1} s", self.duration.as_secs_f32());
        if let Some(i) = self.installed {
            out.push_str(&format!(
                ", dependencies installed in {:.1} s",
                i.as_secs_f32()
            ));
        }
        out.push_str(")\n");
        for (title, body) in [("stdout", &self.stdout), ("stderr", &self.stderr)] {
            if !body.is_empty() {
                out.push_str(&format!("--- {title} ---\n{body}"));
                if !body.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
        if self.stdout.is_empty() && self.stderr.is_empty() {
            out.push_str("(no output)\n");
        }
        if let Some(hint) = self.hint {
            out.push_str(&format!("{hint}\n"));
        }
        if self.cut > 0 {
            out.push_str(&format!(
                "[{} bytes were cut from the middle of the output]\n",
                self.cut
            ));
        }
        for note in &self.notes {
            out.push_str(&format!("note: {note}\n"));
        }
        if let Some(w) = self.writes.as_ref().filter(|w| !w.is_empty()) {
            out.push_str(&w.render());
        }
        out
    }
}

/// The resolved folders of a run, the variables they set, and its fixed read-only reach: the
/// chat's saved tool results (`grants::Resolver::results_reach`), never a grant, so never on a
/// card, in a key or in a digest; `Some(Err)` when the chat has one this run cannot read.
type Granted = (
    Vec<Grant>,
    Vec<(String, String)>,
    Option<Result<Grant, String>>,
);

/// The folders a run is granted, on disk now, and the variables they set: checked against the
/// rules at run time whatever was checked when they were declared and approved. Nothing is
/// resolved for a run with none and no saved tool results, so such a run needs no home folder.
fn resolve_grants(
    ctx: &Context,
    lines: &[GrantLine],
    allowed: &grants::Choices,
    agent_results: Option<&Path>,
) -> Result<Granted, Error> {
    if lines.is_empty() && agent_results.is_none() {
        return Ok((Vec::new(), Vec::new(), None));
    }
    let resolver = ctx
        .home
        .as_deref()
        .ok_or_else(|| "Writer could not find the home folder".to_string())
        .and_then(|home| {
            Ok(
                Resolver::new(home, Some(&ctx.data_dir), &ctx.vault_root, allowed)?
                    .reading(grants::Reading::new(Some(home), agent_results)),
            )
        });
    let resolver = match resolver {
        Ok(r) => r,
        // with no line, only the reach needed the home folder: said in the answer, never a refusal
        Err(why) if lines.is_empty() => return Ok((Vec::new(), Vec::new(), Some(Err(why)))),
        Err(why) => return Err(Error::BadGrant(why)),
    };
    let resolved = resolver.resolve_all(lines).map_err(Error::BadGrant)?;
    let env = resolver.env(&resolved);
    Ok((resolved, env, resolver.results_reach()))
}

/// The reach as this run can have it: it never refuses a run, so what the sandbox cannot honour for
/// it leaves it out, and the second value says why (in the answer). A sandbox that cannot hide
/// ([`Sandbox::can_hide`]) cannot keep what it holds that has keys from the script; a socket in it
/// at the look could be connected to, and the reach must not turn on the unix-socket filter for a
/// run that asks nothing, so it is left out wherever it is (a socket made there after the look is
/// the known limit).
pub(super) fn fit_reach(sandbox: &dyn Sandbox, reach: Grant) -> (Option<Grant>, Option<String>) {
    let why = match unfit(sandbox, !reach.hidden.is_empty(), reach.has_socket) {
        Some(Unfit::CannotHide) => {
            Some("this machine's sandbox cannot hide the keys they may hold (install bubblewrap)")
        }
        Some(Unfit::Socket) => Some("they hold a unix socket"),
        None => None,
    };
    match why {
        Some(why) => (None, Some(why.to_string())),
        None => (Some(reach), None),
    }
}

/// Why the sandbox cannot honour a folder the app hands a run that asked nothing of it (the chat's
/// saved tool results, [`fit_reach`]; its temp folder, [`fit_tmp`]): the one rule for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unfit {
    /// It has entries to hide and this sandbox cannot hide ([`Sandbox::can_hide`]).
    CannotHide,
    /// It held a unix socket at the look, on every sandbox: it must not turn on the unix-socket
    /// filter for a run that asked nothing, nor be connected to.
    Socket,
}

pub(super) fn unfit(sandbox: &dyn Sandbox, hides: bool, has_socket: bool) -> Option<Unfit> {
    if hides && !sandbox.can_hide() {
        Some(Unfit::CannotHide)
    } else if has_socket {
        Some(Unfit::Socket)
    } else {
        None
    }
}

/// Each grant is also at its home-relative path inside the run's `HOME`, linked to the real folder,
/// so a tool that reads `~/.aws/sso/cache` (`expanduser`, the SDK's own default) finds it. A grant
/// under another one is already there through that link (a link made inside it would write into
/// the real folder), and a name the run's own folder already has is left alone. The run's folder
/// removes the links, never what they lead to.
#[cfg(unix)]
fn link_grants(work: &Work, grants: &[Grant]) -> Result<(), Error> {
    let mut done: Vec<PathBuf> = Vec::new();
    // what the run itself already has at its top (`vault/`, `tmp/`, ...) is never replaced
    let own: Vec<std::ffi::OsString> = fs::read_dir(&work.dir)
        .map_err(Error::from)?
        .filter_map(|e| e.ok().map(|e| e.file_name()))
        .collect();
    let mut ordered: Vec<&Grant> = grants.iter().collect();
    ordered.sort_by_key(|g| g.line.rel.len());
    for g in ordered
        .into_iter()
        .filter(|g| g.root() == grants::Root::Home)
    {
        let rel = PathBuf::from(g.line.rel.trim_start_matches("~/"));
        if done.iter().any(|d| rel.starts_with(d)) {
            continue;
        }
        let at = work.dir.join(&rel);
        if rel
            .components()
            .next()
            .is_some_and(|c| own.iter().any(|o| o.as_os_str() == c.as_os_str()))
            || at.symlink_metadata().is_ok()
        {
            continue;
        }
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent).map_err(Error::from)?;
        }
        std::os::unix::fs::symlink(&g.path, &at).map_err(Error::from)?;
        done.push(rel);
    }
    Ok(())
}

#[cfg(not(unix))]
fn link_grants(_: &Work, _: &[Grant]) -> Result<(), Error> {
    Ok(())
}

/// The vault paths of `grants` as staging and copy-back see them. `writable` only: the rows still
/// read and write after the user's choices; else every vault row (all are staged writable, a row the
/// user made read-only is simply never applied).
fn vault_grants(grants: &[Grant], writable_only: bool) -> Vec<stage::WriteGrant> {
    let rel_of = |g: &Grant| {
        g.line
            .rel
            .strip_prefix(grants::VAULT_PREFIX)
            .unwrap_or(&g.line.rel)
            .trim_end_matches('/')
            .to_string()
    };
    let vault: Vec<&Grant> = grants
        .iter()
        .filter(|g| g.root() == grants::Root::Vault)
        .collect();
    // a row the user made read-only inside a folder that stays writable is carved out of it
    let read_only: Vec<String> = vault
        .iter()
        .filter(|g| !g.writable())
        .map(|g| rel_of(g))
        .collect();
    vault
        .into_iter()
        .filter(|g| !writable_only || g.writable())
        .map(|g| {
            let rel = rel_of(g);
            let mut grant = stage::WriteGrant::new(rel.clone(), !g.file);
            if writable_only {
                grant.except = read_only
                    .iter()
                    .filter(|r| {
                        r.strip_prefix(rel.as_str())
                            .is_some_and(|x| x.starts_with('/'))
                    })
                    .cloned()
                    .collect();
            }
            grant
        })
        .collect()
}

/// The vault paths copy-back covers: the whole vault where the machine has a layer (ADR 2026-12-11),
/// else the rows of `grants` (see [`vault_grants`]).
fn vault_rows(layered: bool, grants: &[Grant], writable_only: bool) -> Vec<stage::WriteGrant> {
    if layered {
        vec![stage::WriteGrant::new("", true)]
    } else {
        vault_grants(grants, writable_only)
    }
}

/// Did the script end by itself (an exit code, not a timeout or a kill)? Bubblewrap reports a child
/// that a signal killed as the ordinary exit code `128 + signal`, which a script's own `exit(137)`
/// cannot be told from: under it, a code that high is not taken as an ending by itself.
fn ended_by_itself(done: &Finished, wrapper_hides_signals: bool) -> bool {
    applies(done.timed_out, done.output.code, wrapper_hides_signals)
}

fn applies(timed_out: bool, code: Option<i32>, wrapper_hides_signals: bool) -> bool {
    match code {
        Some(c) => !timed_out && !(wrapper_hides_signals && c > 128),
        None => false,
    }
}

/// A read mount as the sandbox binds it: read-only at its real path, with what the vault hides
/// inside it hidden the way a granted folder's credential files are.
fn mount_grant(m: &stage::Mount) -> Grant {
    Grant {
        line: GrantLine {
            rel: format!("{}{}", grants::VAULT_PREFIX, m.rel),
            mode: grants::Mode::Read,
        },
        path: m.real.clone(),
        real: format!("{}{}", grants::VAULT_PREFIX, m.rel),
        write_pending: false,
        sockets: false,
        has_socket: false,
        file: m.file,
        hidden: m.hidden.clone(),
        reach: false,
    }
}

/// The names of the agent's environment a run keeps: the locale and the time zone.
fn narrow(env: &[(String, String)]) -> Vec<(String, String)> {
    env.iter()
        .filter(|(k, _)| matches!(k.as_str(), "LANG" | "LANGUAGE" | "TZ") || k.starts_with("LC_"))
        .cloned()
        .collect()
}

/// What `uv` needs from the person's environment to reach its index: a proxy and certificates.
/// Never an index URL (it can hold a password) and never the script's.
fn network_vars(env: &[(String, String)]) -> Vec<(String, String)> {
    const NAMES: &[&str] = &[
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "all_proxy",
        "ssl_cert_file",
        "ssl_cert_dir",
        "uv_tls_ca_store",
    ];
    env.iter()
        .filter(|(k, _)| NAMES.contains(&k.to_ascii_lowercase().as_str()))
        .cloned()
        .collect()
}

fn pair(k: &str, v: impl AsRef<str>) -> (String, String) {
    (k.to_string(), v.as_ref().to_string())
}

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The home of everything a run does: its folder is `HOME`, `TMPDIR` and every cache.
fn home_vars(work: &Work) -> Vec<(String, String)> {
    home_vars_in(work, &work.tmp())
}

/// [`home_vars`] with the folder `TMPDIR` names: the run's private `/tmp` when it has one.
fn home_vars_in(work: &Work, tmpdir: &Path) -> Vec<(String, String)> {
    vec![
        pair("HOME", lossy(&work.dir)),
        pair("TMPDIR", lossy(tmpdir)),
        pair("TMP", lossy(tmpdir)),
        pair("TEMP", lossy(tmpdir)),
        pair("XDG_CACHE_HOME", lossy(&work.dir.join("cache"))),
        pair("XDG_CONFIG_HOME", lossy(&work.dir.join("config"))),
        pair("MPLCONFIGDIR", lossy(&work.dir.join("mpl"))),
        pair("NO_COLOR", "1"),
    ]
}

/// Every variable name a run's environment sets itself, for the test that keeps
/// `shared/secret-rules.json` (`reservedNames`) in step: a secret under one of them would
/// override Writer's own value.
#[cfg(test)]
pub fn env_names_set_by_the_sandbox() -> Vec<String> {
    // never dropped: `Work` removes its folder
    let work = std::mem::ManuallyDrop::new(Work {
        dir: PathBuf::from("/nowhere"),
    });
    let mut names: Vec<String> = home_vars(&work).into_iter().map(|(k, _)| k).collect();
    names.extend(grants::variable_names());
    names.extend(
        [
            "MPLBACKEND",
            "PYTHONUNBUFFERED",
            "PATH",
            "DEVELOPER_DIR",
            "UV_CACHE_DIR",
            "UV_NO_CONFIG",
            "UV_PYTHON_DOWNLOADS",
            "UV_LINK_MODE",
            "UV_NO_PROGRESS",
            "LANG",
            "LANGUAGE",
            "TZ",
            "LC_ALL",
        ]
        .map(String::from),
    );
    names
}

#[cfg(unix)]
fn limit(cmd: &mut Command, limits: &Limits) {
    use std::os::unix::process::CommandExt;
    let (memory, file) = (limits.memory, limits.file);
    // SAFETY: only `setrlimit`, which is async-signal-safe, runs between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let set = |resource, value: u64| {
                let l = libc::rlimit {
                    rlim_cur: value as libc::rlim_t,
                    rlim_max: value as libc::rlim_t,
                };
                libc::setrlimit(resource, &l);
            };
            set(libc::RLIMIT_CORE, 0);
            set(libc::RLIMIT_FSIZE, file);
            // macOS ignores the address-space limit; Linux enforces it
            #[cfg(target_os = "linux")]
            set(libc::RLIMIT_AS, memory);
            let _ = memory;
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn limit(_: &mut Command, _: &Limits) {}

/// Are the two lookups of the same grants one and the same, leaving out what the user may have
/// chosen or a socket that appeared between them (unix sockets, [`grants::Grant::has_socket`])?
fn same_but_sockets(a: &[grants::Grant], b: &[grants::Grant]) -> bool {
    let plain = |gs: &[grants::Grant]| -> Vec<grants::Grant> {
        gs.iter()
            .cloned()
            .map(|g| grants::Grant {
                sockets: false,
                has_socket: false,
                ..g
            })
            .collect()
    };
    plain(a) == plain(b)
}

/// A pipe that holds `bytes` and whose read end the spawned program inherits (the other end is
/// closed): the descriptor to keep open until the spawn, and its number for the argument list.
#[cfg(unix)]
pub(super) fn seccomp_pipe(
    bytes: &[u8],
    cmd: &mut Command,
) -> Result<(std::os::fd::OwnedFd, std::os::fd::RawFd), Error> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let mut fds = [0 as libc::c_int; 2];
    // close-on-exec from the start, so no program started meanwhile inherits either end
    // SAFETY: the call fills two descriptors that this function owns from here on.
    #[cfg(target_os = "linux")]
    let made = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    // (macOS has no `pipe2`; the filter is only handed to bubblewrap, which is Linux)
    // SAFETY: as above; the flag is set at once, on a descriptor that is valid and ours.
    #[cfg(not(target_os = "linux"))]
    let made = unsafe {
        let made = libc::pipe(fds.as_mut_ptr());
        if made == 0 {
            for fd in fds {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        made
    };
    if made != 0 {
        return Err(Error::Io(
            "could not make a pipe for the sandbox filter".into(),
        ));
    }
    // SAFETY: both are fresh, valid and owned only here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let mut w = std::fs::File::from(write);
    w.write_all(bytes).map_err(Error::from)?;
    drop(w);
    let number = read.as_raw_fd();
    // SAFETY: between fork and exec the closure only clears one flag with `fcntl`.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(number, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((read, number))
}

#[cfg(not(unix))]
fn seccomp_pipe(_: &[u8], _: &mut Command) -> Result<((), i32), Error> {
    Err(Error::Io("the sandbox filter needs a unix system".into()))
}

/// Runs a wrapped program to its end. `limits`: the script's, `None` for the install phase.
#[allow(clippy::too_many_arguments)]
fn exec(
    spawner: &Spawner,
    wrapped: Wrapped,
    cwd: &Path,
    env: Vec<(String, String)>,
    timeout: Duration,
    max_out: u64,
    limits: Option<&Limits>,
    on_unswept: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<Finished, Error> {
    let mut cmd = Command::new(&wrapped.program);
    // a seccomp program rides on a pipe the wrapper reads (`bwrap --seccomp`); `_filter` keeps the
    // read end open until the child has been spawned
    let (args, _filter) = match &wrapped.seccomp {
        Some(bytes) => {
            let (fd, number) = seccomp_pipe(bytes, &mut cmd)?;
            let args = wrapped
                .args
                .iter()
                .map(|a| {
                    if a == super::policy::SECCOMP_FD {
                        OsString::from(number.to_string())
                    } else {
                        a.clone()
                    }
                })
                .collect::<Vec<_>>();
            (args, Some(fd))
        }
        None => (wrapped.args.clone(), None),
    };
    cmd.args(&args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(l) = limits {
        limit(&mut cmd, l);
    }
    // Landlock confines the child itself, just before it executes
    if let Some(plan) = &wrapped.confine {
        super::landlock_sandbox::confine(&mut cmd, plan).map_err(Error::NoSandbox)?;
    }
    let mut opts = RunOptions::new(timeout)
        .max_out(max_out)
        .kill_group_on_exit();
    if let Some(hook) = on_unswept {
        opts = opts.on_unswept(hook);
    }
    process_run::run_to_end(spawner, cmd, &opts, Keep::Ends).map_err(|e| match e {
        RunError::Absent => Error::Io("the sandbox or interpreter program is missing".into()),
        RunError::Timeout => Error::Io("timed out".into()),
        RunError::Cancelled => Error::Io("cancelled".into()),
        RunError::Io(k) => Error::Io(k),
    })
}

/// [`toolchain::prefix`] of `python` for this run: its home folder, vault and Writer's data.
fn interpreter_root(ctx: &Context, python: &Path) -> Result<PathBuf, Error> {
    toolchain::prefix(python, &ctx.env, Some(&ctx.vault_root), &ctx.data_dir)
}

/// The last lines of what uv said, for an error message.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

/// The environment for `deps` under `base`, built when it is not there: `(folder, install time)`.
/// Phase one of a run, and the only one with network (module doc).
fn ensure_env(
    ctx: &Context,
    uv: &Path,
    deps: &[String],
    base: &Path,
    work: &Work,
) -> Result<(PathBuf, Option<Duration>), Error> {
    let envs = base.join("envs");
    let cache = base.join("uv-cache");
    for d in [&envs, &cache] {
        fs::create_dir_all(d).map_err(Error::from)?;
    }
    // the server's interpreter, never the one uv would find
    let python = match &ctx.server {
        Some(_) => Some(toolchain::on_server(
            ctx.settings.binary.as_deref(),
            ctx.find,
        )?),
        None => None,
    };
    let real = python.as_deref().map(Path::canonicalize).transpose()?;
    let key = envs::key(deps, real.as_deref());
    let dir = envs.join(&key);
    if envs::ready(&dir) {
        envs::touch(&dir);
        return Ok((dir, None));
    }
    if ctx.server.as_ref().is_some_and(Rule::reaches_bus) {
        return Err(Error::Install(NO_INSTALL.into()));
    }
    let started = Instant::now();
    let tmp = envs.join(format!("{key}.tmp-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir(&tmp).map_err(Error::from)?;
    let built = build_env(ctx, uv, python.as_deref(), deps, &tmp, &cache, work);
    if let Err(e) = built {
        let _ = fs::remove_dir_all(&tmp);
        log::warn!("python environment failed");
        return Err(e);
    }
    fs::write(tmp.join(".ready"), "").map_err(Error::from)?;
    if envs::ready(&dir) {
        // a concurrent run made the same environment first: use its
        let _ = fs::remove_dir_all(&tmp);
    } else {
        // what is there is unusable (its interpreter went away): out of the way, then the swap
        envs::clear_stale(&dir)?;
        fs::rename(&tmp, &dir).map_err(Error::from)?;
    }
    envs::trim(
        &envs,
        &dir,
        ctx.limits.max_envs,
        ctx.limits.max_env_bytes,
        ctx.limits.env_grace,
    );
    let took = started.elapsed();
    log::info!(
        "python environment built: deps={} ms={}",
        deps.len(),
        took.as_millis()
    );
    Ok((dir, Some(took)))
}

fn build_env(
    ctx: &Context,
    uv: &Path,
    python: Option<&Path>,
    deps: &[String],
    env_dir: &Path,
    cache: &Path,
    work: &Work,
) -> Result<(), Error> {
    let policy = Policy {
        reads: Reads::Everything {
            but: ctx
                .server
                .as_ref()
                .map_or_else(Vec::new, |r| r.protected.clone()),
        },
        writes: vec![env_dir.to_path_buf(), cache.to_path_buf(), work.dir.clone()],
        grants: Vec::new(),
        network: true,
        cwd: work.dir.clone(),

        overlays: Vec::new(),
        tmp: None,
    };
    let path = ctx
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let mut env = narrow(&ctx.env);
    env.extend(network_vars(&ctx.env));
    env.extend(home_vars(work));
    env.extend([
        pair("PATH", path),
        pair("UV_CACHE_DIR", lossy(cache)),
        pair("UV_NO_CONFIG", "1"),
        pair("UV_PYTHON_DOWNLOADS", "never"),
        pair("UV_LINK_MODE", "clone"),
        pair("UV_NO_PROGRESS", "1"),
    ]);
    let os = |s: &str| OsString::from(s);
    let mut steps: Vec<Vec<OsString>> = vec![vec![
        os("venv"),
        env_dir.into(),
        os("--python-preference"),
        os("system"),
    ]];
    if let Some(python) = python {
        steps[0].extend([os("--python"), python.into()]);
    }
    if !deps.is_empty() {
        let requirements = work.dir.join("requirements.txt");
        fs::write(&requirements, deps.join("\n") + "\n").map_err(Error::from)?;
        steps.push(vec![
            os("pip"),
            os("install"),
            os("--python"),
            envs::python(env_dir).into(),
            os("--no-build"),
            os("-r"),
            requirements.into(),
        ]);
    }
    for args in steps {
        let wrapped = ctx
            .sandbox
            .wrap(&policy, uv, &args)
            .map_err(Error::NoSandbox)?;
        let done = exec(
            ctx.spawner,
            wrapped,
            &work.dir,
            env.clone(),
            ctx.limits.install_timeout,
            ctx.limits.max_out,
            None,
            None,
        )?;
        if done.timed_out {
            return Err(Error::Install(format!(
                "uv took longer than {} s",
                ctx.limits.install_timeout.as_secs()
            )));
        }
        if done.output.code != Some(0) {
            return Err(Error::Install(tail(&format!(
                "{}\n{}",
                done.output.stdout, done.output.stderr
            ))));
        }
    }
    Ok(())
}

/// Run one request: the whole of the module doc.
pub fn run(ctx: &Context, req: &Request) -> Result<Report, Error> {
    let requirements = deps::merge(&req.code, &req.dependencies)?;
    // a run on a staged root (ADR 2026-12-16) has that tree and nothing else: refused here, in one
    // place, before anything is made
    let staged_root = req.staged_root.as_ref();
    if staged_root.is_some() {
        let reach = [
            (
                !requirements.is_empty(),
                "dependencies (a script here uses the standard library only)",
            ),
            (!req.files.is_empty(), "vault files"),
            (!req.grants.is_empty(), "folders"),
            (!req.secrets.is_empty(), "secrets"),
            (req.agent_results.is_some(), "a chat's saved tool results"),
            (req.chat_tmp.is_some(), "a chat's temp folder"),
            (req.staged_entry.is_some(), "a skill's folder"),
            (ctx.settings.network, "the network"),
        ];
        if let Some((_, what)) = reach.iter().find(|(asked, _)| *asked) {
            return Err(Error::BadFile(format!("this run cannot have {what}")));
        }
    }
    // the layer the vault gets: none for a staged root, which is never the vault
    let offered = if staged_root.is_some() {
        Layer::Mounts
    } else {
        ctx.layer
    };
    // a staged root runs on python itself: it installs nothing, so an environment step would only
    // cost time no budget of its caller counts (`toolchain::staged`)
    let chosen = if staged_root.is_some() {
        Toolchain::Python(toolchain::staged(ctx.settings.binary.as_deref(), ctx.find)?)
    } else if ctx.server.is_some() && requirements.is_empty() {
        Toolchain::Python(toolchain::on_server(
            ctx.settings.binary.as_deref(),
            ctx.find,
        )?)
    } else {
        toolchain::select(
            ctx.settings.binary.as_deref(),
            ctx.find,
            !requirements.is_empty(),
        )?
    };
    // ADR 2026-12-11: where the machine has a copy-on-write layer the whole vault is the run's and a
    // vault ` rw` line is a no-op (said in the answer); else the 2026-12-10 rules stand
    let layered = offered != Layer::Mounts;
    let (lines, dropped) = grants::drop_vault_lines(req.grants.clone(), layered);
    let ignored: Vec<String> = req
        .ignored_vault_lines
        .iter()
        .cloned()
        .chain(dropped)
        .collect();
    // before anything is made: a grant that breaks a rule or is gone leaves nothing behind
    let (mut grants, grant_env, reach) =
        resolve_grants(ctx, &lines, &req.allowed, req.agent_results.as_deref())?;
    // the chat's saved tool results, read-only and asked of no one: one this run cannot read is
    // said in the answer, never a refused run
    let (reach, reach_refused) = match reach {
        Some(Ok(g)) => fit_reach(ctx.sandbox, g),
        Some(Err(why)) => (None, Some(why)),
        // nothing saved yet: silent, unless a line named it (that input is missing)
        None if req.reach_named => (None, Some("nothing is saved there yet".to_string())),
        None => (None, None),
    };
    let mut folders = grants::folders(&grants);
    // a run that can send data out (the network, a secret) says what it reads on its card: the whole
    // vault in its approval key too (ADR 2026-12-11, 6: an approval given without it never covers
    // it), the chat's saved tool results as one row in nothing approved (decided 2026-12-17)
    let sends_out = ctx.settings.network || !req.secrets.is_empty();
    if layered && sends_out {
        folders.push(grants::whole_vault_folder());
        folders.sort_by_key(grants::Folder::key);
    }
    // the fallback only (no layer): a vault write is the app's to approve (a card, a Changes record),
    // so a run nobody can ask never writes the vault. Where there is a layer the app's absence means
    // the changes are not applied (`apply` below), not that the run is refused
    let write_requested = grants
        .iter()
        .any(|g| g.root() == grants::Root::Vault && g.writable());
    if write_requested && ctx.secrets.is_none() {
        return Err(Error::BadGrant(
            "writing to the vault needs Writer's approval, which only the app can give: run it from the agent".into(),
        ));
    }
    if req
        .approved_folders
        .as_ref()
        .is_some_and(|k| *k != grants::keys(&folders))
    {
        return Err(Error::BadGrant(
            "a folder changed after it was approved; ask again".into(),
        ));
    }
    // a staged skill run puts its folder at ~/skill in the sandbox home: a home grant rooted
    // there would silently read the staged tree instead of the user's folder (and writes
    // would vanish with the run), so it is refused instead (ADR 2026-12-12, review round)
    if req.staged_entry.is_some() {
        for g in &grants {
            let rel = g.line.rel.trim_start_matches("~/");
            if g.root() == grants::Root::Home && rel.split('/').next() == Some(stage::SKILL_ROOT) {
                return Err(Error::BadGrant(format!(
                    "{}: a skill run stages its folder at ~/{} in the sandbox, so this folder grant cannot be honoured; remove the grant",
                    g.line.text(),
                    stage::SKILL_ROOT
                )));
            }
        }
    }
    let base = stage::python_base(&ctx.data_dir)?;
    let runs = stage::boot_dir(&base, "runs", ctx.boot.as_deref())?;
    let layers = stage::boot_dir(&base, "layers", ctx.boot.as_deref())?;
    stage::sweep(&runs, Duration::from_secs(3600), |_| true);
    stage::sweep(&layers, Duration::from_secs(3600), |_| true);
    stage::sweep(
        &base.join("envs"),
        ctx.limits.install_timeout,
        envs::is_leftover,
    );
    let work = Work::create(&runs)?;
    // a skill run stages its whole folder read-only and executes the staged entry itself (ADR
    // 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit,
    // addendum 2026-12-15); a plain run writes its code alone, as before
    // a vault or project skill (one with a vault path) may change its own `references/` and
    // `assets/` (ADR 2026-12-12 addendum, decided with the maintainer); a global one may not
    let skill_view = req
        .skill_view
        .as_deref()
        .filter(|_| req.staged_entry.is_some());
    // the vault path of a skill whose data this run may change: none on a layer where skill data
    // write-back is off (`Layer::writes_skill_data`), and none without a Changes record for Undo
    // (a skill run with no chat; the fallback would otherwise apply vault writes without one), so
    // the whole folder is read-only there and the run says so
    let data_view = skill_view.filter(|_| {
        offered.writes_skill_data() && ctx.secrets.is_some_and(|a| a.records_changes())
    });
    let (staged_entry, skill_start) = match &req.staged_entry {
        Some(entry) => {
            let staged = stage::write_skill(&work, &req.staged_skill, entry, data_view.is_some())?;
            (Some(staged.entry.clone()), Some(staged))
        }
        None => {
            fs::write(work.script(), &req.code).map_err(Error::from)?;
            (None, None)
        }
    };
    // what the skill's real data files were as the run began: what a change of them is judged on
    // the real folder the data changes are for, as the run begins: they are applied only to it
    let skill_identity =
        data_view.and_then(|v| super::skill::real_identity(&ctx.vault_root.join(v)));
    // and the vault path it really is (through a linked skills folder): written there, no link on
    // the way
    let skill_real_view = data_view.map(|v| super::skill::real_view(&ctx.vault_root, v));
    let skill_real = skill_real_view
        .as_deref()
        .map(|v| super::skill::skill_start(&ctx.vault_root, v, &req.staged_skill))
        .unwrap_or_default();
    // `files=`: validated whatever the layer; the paths a run on the fallback reads, and what an
    // approval of the files is tied to (`staged_digest`)
    // the skills a link reaches, protected by their real path too: looked for once, for every step
    // of this run (a vault past the project walk's bounds refuses every run, before anything runs)
    let linked = if staged_root.is_some() {
        super::skill::LinkedSkills::none()
    } else {
        super::skill::LinkedSkills::of(&ctx.vault_root)
            .map_err(|e| Error::BadFile(super::skill::run_refused(&e)))?
    };
    let file_mounts = stage::mounts_in(&ctx.vault_root, &req.files, &linked)?;
    // what the run sees of the vault: all of it where there is a layer, else the named paths
    // (read-only mounts, ADR 2026-12-10, 3b: no file or size limit)
    // a vault the overlay cannot be made for because it could not be looked through for what it
    // hides (an unreadable folder, too many entries) is read-only for this run, like a clone that
    // fails: the named files are mounted, and the answer says why
    let mut unscanned: Option<String> = None;
    let mounts = if offered == Layer::Clone {
        // the clone leaves hidden entries out as it copies: no walk for a list of them
        vec![stage::whole_vault_mount(&ctx.vault_root)]
    } else if layered {
        match stage::mounts_in(&ctx.vault_root, &["/".to_string()], &linked) {
            Ok(m) => m,
            Err(e) => {
                unscanned = Some(super::writeback::unscanned(&e.to_string()));
                file_mounts.clone()
            }
        }
    } else {
        file_mounts.clone()
    };
    let staged: Vec<String> = file_mounts
        .iter()
        .map(|m| {
            if m.rel.is_empty() {
                "/".into()
            } else {
                m.rel.clone()
            }
        })
        .collect();
    // the layer this run's vault paths are in: copy-on-write where the machine has it, else the
    // read-only mounts with the written paths staged (ADR 2026-12-10, 3b)
    let layer = if unscanned.is_some() {
        Layer::Mounts
    } else {
        super::layer::possible(offered, &mounts, &vault_rows(layered, &grants, false))
    };
    // a run approved on its paths runs on exactly those paths
    if let Some(approved) = &req.staged_digest {
        if stage::mounts_digest(&file_mounts) != *approved {
            return Err(Error::BadFile(
                "the files this run reads changed after they were approved; ask again".into(),
            ));
        }
    }
    // the chat's temp folder has room, before anyone is asked: a full one refuses the run, in one
    // line, and nothing runs (ADR 2026-12-17, 1). Not part of the digest or of any approval
    if let Some(tmp) = &req.chat_tmp {
        tmp.check_room().map_err(Error::BadFile)?;
    }
    // A run that names secrets is decided here, on what the app observed: after staging (so the
    // files' contents are in the digest) and before anything executes or installs. The values
    // exist from this point only, and only in this function's `values`.
    // A run that names none is decided there too when the caller asked (`Context::ask`): the same
    // card, no value.
    let (values, read_only, approver_sockets) = if req.secrets.is_empty() && !ctx.ask {
        (
            super::secrets::SecretPairs::default(),
            Vec::new(),
            Vec::new(),
        )
    } else {
        let approver = ctx.secrets.ok_or_else(|| {
            Error::Denied(super::secrets::Denied::Unavailable(
                "this run needs the Writer app to approve it, which only the app can do".into(),
            ))
        })?;
        let digest = super::secrets::call_digest(
            &req.code,
            &requirements,
            &req.secrets,
            &grants::keys(&folders),
            ctx.settings.network,
            &stage::mounts_digest(&file_mounts),
            req.timeout.as_secs(),
        );
        // the folder as the run can have it at this first look (the second look, after the card,
        // may differ: the answer says so then)
        let (tmp_at_the_card, _) = tmp_for_run(ctx.sandbox, req.chat_tmp.as_ref())?;
        let values = approver
            .approve(&super::secrets::RunCall {
                names: &req.secrets,
                folders: &folders,
                online: ctx.settings.network,
                digest: &digest,
                code: &req.code,
                requirements: &requirements,
                files: &staged,
                timeout_secs: req.timeout.as_secs(),
                info: grants::InfoRows {
                    saved_results: reach.is_some() && sends_out,
                    // (a card that opens only because the run sends data out, as the saved results'
                    // row says it: the folder is no reason for a card)
                    chat_temp: tmp_at_the_card.is_some() && sends_out,
                },
            })
            .map_err(Error::Denied)?;
        (values, approver.read_only(), approver.sockets())
    };
    // the folders that had sockets allowed when the user approved: a skill's card or record says
    // (`approved_sockets`), else the approver of the run
    let approved_sockets = req.approved_sockets.clone().unwrap_or(approver_sockets);
    // what the user made read-only on the card, before the policy is built; the comparison below
    // is made on the same downgraded set
    grants::make_read_only(&mut grants, &read_only);

    // what is copied back after the run: the whole vault where there is a layer, else the paths the
    // user left writable
    let write_grants = vault_rows(layered, &grants, true);

    // before an environment is installed: what cannot be made safe, or is not allowed, stops here
    if cfg!(target_os = "linux") {
        grants::check_socket_mix(&grants).map_err(|e| Error::BadGrant(e.into()))?;
    }
    // writing is the user's to allow, per folder (`grants::Choices`): a run that still asks
    // for it where it is not allowed does not start, whatever else was approved
    if let Some(g) = grants.iter().find(|g| g.write_pending) {
        return Err(Error::BadGrant(format!(
            "{} is not allowed to write yet: allow it on the card, or ask for read-only",
            g.real
        )));
    }

    // Built once: every text this run returns, a report or an error, goes through it. The secrets'
    // values become `[NAME]`; the chat's temp folder path, in every spelling, becomes `$TMPDIR`
    // (ADR 2026-12-18: the agent reaches the folder through its tools and is not given the path).
    // The path is a redaction, never a secret: the scans for a leaked value skip it.
    let scrub = super::secrets::Scrubber::new(&values.0);
    let scrub = match &req.chat_tmp {
        Some(tmp) => scrub.redacting(super::chat_tmp::TMPDIR_NAME, &tmp.spellings()),
        None => scrub,
    };
    // Held until the function returns, which is after the scan of the chat's temp folder for the
    // value below, so it drops on every path (an error, a panic too): until then the agent's
    // tools do not read the folder (`TempRoot::secret_run_in_flight`).
    let secret_run = req
        .chat_tmp
        .as_ref()
        .filter(|_| !scrub.is_empty())
        .map(|tmp| tmp.begin_secret_run());
    // The scan of the chat's temp folder for the value (ADR 2026-12-17, "secrets"): a value the run
    // was given, written there where its other runs and the agent read it with no card of their own,
    // is removed. From when the script began (set where it does), once, on EVERY way out: a run that
    // is stopped or fails after its script wrote the value is scanned too, never handed back to
    // reads unscanned. Nothing to scan before the script began.
    let scan_since = std::cell::Cell::new(None::<std::time::SystemTime>);
    let scanned = std::cell::OnceCell::new();
    let scan_secrets = || -> SecretScan {
        *scanned.get_or_init(|| match (&req.chat_tmp, scan_since.get()) {
            (Some(tmp), Some(since)) => {
                tmp.remove_files_with_secrets(since, scrub.scan_overlap(), &|bytes| {
                    scrub.contains(bytes)
                })
            }
            _ => SecretScan::default(),
        })
    };
    let launch = || -> Result<Report, Error> {
        let (python, mut roots, installed) = match &chosen {
            Toolchain::Uv(uv) => {
                let (dir, took) = ensure_env(ctx, uv, &requirements, &base, &work)?;
                let root = interpreter_root(ctx, &envs::python(&dir))?;
                (envs::python(&dir), vec![root, dir], took)
            }
            Toolchain::Python(py) => (py.clone(), vec![interpreter_root(ctx, py)?], None),
        };
        roots.dedup();

        // the folders are what was approved, or the run does not start: a link that was re-pointed
        // since the card (or since the first look) is another folder. Unix sockets are the user's
        // choice at run time, so they are not compared: they are checked against the snapshot of
        // the approval, and the policy is built from this fresh look
        let (mut again, _, reach_again) =
            resolve_grants(ctx, &lines, &req.allowed, req.agent_results.as_deref())?;
        grants::make_read_only(&mut again, &read_only);
        if !same_but_sockets(&again, &grants) {
            return Err(Error::BadGrant(
                "a folder changed after it was approved; ask again".into(),
            ));
        }
        // the saved tool results too: a link made since the first look is another folder (one
        // that appeared since is not bound: the first look decided)
        if reach
            .as_ref()
            .is_some_and(|r| reach_again.and_then(Result::ok).as_ref() != Some(r))
        {
            return Err(Error::BadGrant(
                "this chat's saved tool results changed as the run began; run it again".into(),
            ));
        }
        if again
            .iter()
            .any(|g| g.sockets && !approved_sockets.contains(&g.real))
        {
            return Err(Error::BadGrant(grants::SOCKETS_AFTER_APPROVAL.into()));
        }
        // bound read-only like a grant, never approved as one
        again.extend(reach.iter().cloned());
        // the chat's temp folder, as this run can have it
        // (looked at again: the folder may have changed while the card was open or the packages
        // installed, as the saved-results folder is, `reach_again`)
        let (chat_tmp, tmp_refused) = tmp_for_run(ctx.sandbox, req.chat_tmp.as_ref())?;
        let binds_tmp = ctx.sandbox.name() == "bwrap";
        let writes = vec![work.dir.clone()];
        // the vault's write rows are staged and copied back, never bound; what it reads is mounted
        // read-only from the real vault (hidden entries hidden), laid out under `vault/`
        again.retain(|g| g.root() == grants::Root::Home);
        let landlock = ctx.sandbox.name() == "landlock";
        let write_rows = vault_rows(layered, &grants, false);
        // a machine that offers a layer but could not make one for this vault (a clone that failed
        // after the probe said it would work): the vault is read-only for this run, the named
        // files only, and the answer says why
        let mut degraded: Option<String> = None;
        let (mut active, mut overlays) = if let Some(tree) = staged_root {
            // the staged root where the vault would be, writable: the tree layer over it is how
            // the run began, and nothing of the vault is laid out
            stage::write_root(&work, &tree.files)?;
            let baseline = super::writeback::baseline_of(&work.vault())?;
            (
                super::layer::Active::tree(baseline, Default::default(), &work, &layers)?,
                Vec::new(),
            )
        } else {
            match super::layer::start(
                layer,
                ctx.sandbox,
                &ctx.vault_root,
                &work,
                &layers,
                &mounts,
                &write_rows,
                &linked,
            )? {
                Ok((active, overlays)) => (active, overlays),
                Err(cause) => {
                    // no layer here: the written paths are staged (copied, no limit) and the rest is
                    // mounted read-only; the copy-back compares the staged tree with how it began
                    degraded = layered.then(|| unscanned.clone().unwrap_or(cause));
                    let write_rows = if layered { Vec::new() } else { write_rows };
                    let start = stage::stage_writable(
                        &ctx.vault_root,
                        &work.vault(),
                        &write_rows,
                        &linked,
                    )?;
                    // what the vault hides is looked at again now, not as it was before the approval
                    // and the install: a secret-named file made meanwhile is hidden too
                    let fresh = stage::mounts_in(&ctx.vault_root, &req.files, &linked)?;
                    if stage::mounts_digest(&fresh) != stage::mounts_digest(&file_mounts) {
                        return Err(Error::BadFile(
                            "the files this run reads changed after they were approved; ask again"
                                .into(),
                        ));
                    }
                    stage::link_mounts(&work.vault(), &fresh, &write_rows, landlock)?;
                    again.extend(
                        fresh
                            .iter()
                            .filter(|m| !(m.file && landlock))
                            .map(mount_grant),
                    );
                    let baseline = super::writeback::baseline_of(&work.vault())?;
                    (
                        super::layer::Active::tree(baseline, start, &work, &layers)?,
                        Vec::new(),
                    )
                }
            }
        };
        // the running skill's own folder at its vault path, read-only: the one thing the view
        // shows of what it hides (ADR 2026-12-12 addendum 2026-12-15, point 2)
        // a view that cannot be made is not a failed run: the skill-relative tree is still there,
        // and the answer says the vault path is not
        let mut view_missing = false;
        if let Some(rel) = skill_view {
            let shown = active
                .show_skill(&mut overlays, &work, rel, data_view.is_some())
                .unwrap_or_else(|e| {
                    log::warn!("python run: the skill's vault path view failed: {e}");
                    false
                });
            if !shown {
                log::info!(
                    "python run: the skill's vault path could not be shown in this run's view"
                );
                view_missing = true;
            }
        }
        let policy = Policy {
            reads: Reads::Only(roots),
            writes,
            grants: again,
            network: ctx.settings.network,
            // the vault root, whatever folder the agent's shell is in (ADR 2026-12-11); the run's own
            // entries (`tmp/`, the home links) are in the folder above it
            cwd: work.vault(),
            overlays,
            tmp: chat_tmp.clone(),
        };
        // `-I` also takes the script's folder off `sys.path` (safe-path), which would hide a
        // staged skill's siblings: a staged run keeps the same isolation as `-E -s` (no
        // `PYTHON*` env, no user site) and lets Python's own rule put the entry's folder first,
        // so `import helper` resolves with no custom path manipulation (ADR 2026-12-12-...).
        let (flags, script_path): (&[&str], PathBuf) = match &staged_entry {
            Some(p) => (&["-E", "-s", "-B", "-u", "-X", "utf8"], p.clone()),
            None => (&["-I", "-B", "-u", "-X", "utf8"], work.script()),
        };
        let args: Vec<OsString> = flags
            .iter()
            .map(OsString::from)
            .chain([script_path.into()])
            .chain(req.args.iter().map(OsString::from))
            .collect();
        link_grants(
            &work,
            &grants.iter().chain(&reach).cloned().collect::<Vec<_>>(),
        )?;
        let wrapped = ctx
            .sandbox
            .wrap(&policy, &python, &args)
            .map_err(Error::NoSandbox)?;
        let mut env = narrow(&ctx.env);
        // TMPDIR: the chat's temp folder by its real path, the same inside and outside the sandbox
        // (ADR 2026-12-17); with none, the run's own `/tmp` under bubblewrap (a tmpfs of its own),
        // else its folder's `tmp/` (mode 0700, deleted with the run folder); the machine's temp
        // folders are in no rule
        let tmpdir = match &chat_tmp {
            Some(tmp) => tmp.path.clone(),
            None if binds_tmp => PathBuf::from("/tmp"),
            None => work.tmp(),
        };
        env.extend(home_vars_in(&work, &tmpdir));
        env.push(pair("MPLBACKEND", "Agg"));
        env.push(pair("PYTHONUNBUFFERED", "1"));
        // the tool's own variable for each granted folder (the run's HOME is its own folder)
        env.extend(grant_env.iter().cloned());
        // the one place a secret enters a run: the script's own environment, after the install phase
        env.extend(values.0.iter().cloned());
        // the interpreter's own folder first, so a script that starts `python3` gets the one it runs
        // on: it need not be in `/usr/bin` (the server image has none there)
        let bin = lossy(python.parent().unwrap_or(Path::new("/")));
        env.push(pair("PATH", format!("{bin}:/usr/bin:/bin")));
        // the system tool stubs (`xcrun`) look here instead of asking where the tools are
        if Path::new("/Library/Developer/CommandLineTools").is_dir() {
            env.push(pair("DEVELOPER_DIR", "/Library/Developer/CommandLineTools"));
        }

        let started = Instant::now();
        // (a margin: a file changed just before the script began is looked at too)
        let began_at = std::time::SystemTime::now()
            .checked_sub(Duration::from_secs(2))
            .unwrap_or(std::time::UNIX_EPOCH);
        // only a run given the shared folder and a secret can have written a value there
        scan_since.set((chat_tmp.is_some() && !scrub.is_empty()).then_some(began_at));
        let unswept = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = exec(
            ctx.spawner,
            wrapped,
            &work.vault(),
            env,
            req.timeout,
            ctx.limits.max_out,
            Some(&ctx.limits),
            Some(Arc::new({
                // a process of the run that could not be ended may change the chat's temp folder
                // after the run: it is then no one's to call safe until the chat ends
                let (tmp, said) = (req.chat_tmp.clone(), Arc::clone(&unswept));
                move || {
                    said.store(true, std::sync::atomic::Ordering::SeqCst);
                    if let Some(t) = &tmp {
                        t.taint();
                    }
                }
            })),
        )?;
        let duration = started.elapsed();
        // the staged skill folder, out of the script's reach, and what the run did to it: the
        // changes of a vault or project skill's data join the copy-back, the rest is read-only
        let mut skill_at_view: Vec<String> = Vec::new();
        let mut skill_data_note: Option<String> = None;
        let (mut skill_part, _skill_dir, mut skill_read_only) = match &skill_start {
            None => (None, None, Vec::new()),
            Some(st) => {
                let (dir, changes) = match super::skill::take_skill(&work, st, &layers) {
                    Some((held, at)) => {
                        let ch = super::skill::skill_changes(&at, st, data_view);
                        (Some((held, at)), ch)
                    }
                    // not the folder that was staged: nothing of it is read or applied
                    None => (
                        None,
                        super::skill::SkillChanges {
                            read_only: vec![String::new()],
                            ..Default::default()
                        },
                    ),
                };
                let read_only = changes.read_only.clone();
                let part = data_view.map(|v| super::layer::SkillWriteBack {
                    view: v.to_string(),
                    real: skill_real_view.clone().unwrap_or_else(|| v.to_string()),
                    dir: dir.as_ref().map(|(_, at)| at.clone()).unwrap_or_default(),
                    changes,
                    start: skill_real.clone(),
                    identity: skill_identity,
                });
                (part, dir, read_only)
            }
        };
        // copy-back (docs/decisions/2026-12-10-let-a-skill-script-or-a-python-run-write-to-the-vault-by-copy-back-and-to-tmp.md): only a run that ended by itself, any exit code, applies
        // anything; a timeout or a kill applies nothing
        // a staged root's changes are the caller's to judge: read back, never applied anywhere
        let mut root: Option<super::layer::RootChanges> = None;
        let writes = if let Some(staged) = staged_root {
            // only a script that exited 0 has a result: a failed one answers its report (exit
            // code, stderr) with nothing read back
            if ended_by_itself(&done, binds_tmp) && done.output.code == Some(0) {
                // a copy the script made unreadable or replaced is a result not taken, said as
                // one (the run itself ended), never an error that invites the call again
                root = Some(
                    active
                        .root_changes(&work, &staged.caps)
                        .unwrap_or_else(|e| super::layer::RootChanges {
                            over: Some(format!("the run's folder could not be read back: {e}")),
                            ..Default::default()
                        }),
                );
            }
            None
        } else if let Some(cause) = &degraded {
            Some(super::writeback::WriteReport::nothing(
                super::writeback::no_layer(cause),
            ))
        } else if ended_by_itself(&done, binds_tmp) && !ctx.spawner.token().is_cancelled() {
            // (a run whose token fired after its script exited, a Stop or a caller that went away,
            // applies nothing either: it takes the branch below)
            // with no Changes record for Undo (a plain terminal, an agent Writer did not start, a
            // skill run with no chat) a layered run sees the vault but applies nothing (ADR
            // 2026-12-11, 6); the fallback never gets this far without an approver (above)
            let apply = ctx.secrets.is_some_and(|a| a.records_changes()) || !layered;
            // what the run changed in its skill's `references/` and `assets/` is kept only for the
            // folder it began with, and only with a yes: remembered, or asked now, in this call,
            // before anything is written (ADR 2026-12-12 addendum, decided with the maintainer)
            if let Some(part) = skill_part.as_mut().filter(|p| !p.changes.apply.is_empty()) {
                let paths: Vec<String> =
                    part.changes.apply.iter().map(|(p, _)| p.clone()).collect();
                let answer = if !part.running().still_there(&ctx.vault_root) {
                    super::secrets::KeepData::Discarded(super::writeback::SKILL_GONE.into())
                } else if ctx.spawner.token().is_cancelled() {
                    super::secrets::KeepData::Discarded(super::writeback::RUN_STOPPED.into())
                } else {
                    let changes = super::skill::data_changes(part);
                    ctx.secrets.map_or(
                        super::secrets::KeepData::Discarded(super::secrets::NOBODY_TO_ASK.into()),
                        |a| a.keep_skill_data(&changes),
                    )
                };
                // the folder looked at again after a yes: deleted or replaced while the card was
                // open, its data changes go nowhere
                let answer = match answer {
                    super::secrets::KeepData::Kept
                        if !part.running().still_there(&ctx.vault_root) =>
                    {
                        super::secrets::KeepData::Discarded(super::writeback::SKILL_GONE.into())
                    }
                    other => other,
                };
                if let super::secrets::KeepData::Discarded(why) = answer {
                    skill_data_note = Some(super::writeback::data_not_kept_note(&paths, &why));
                    part.changes.apply.clear();
                }
            }
            // the token looked at once more, after the keep card (it may have waited minutes) and
            // right before the copy-back: a run that was stopped meanwhile writes nothing
            let stopped = ctx.spawner.token().is_cancelled();
            if stopped {
                if let Some(part) = skill_part.as_mut().filter(|p| !p.changes.apply.is_empty()) {
                    let paths: Vec<String> =
                        part.changes.apply.iter().map(|(p, _)| p.clone()).collect();
                    skill_data_note = Some(super::writeback::data_not_kept_note(
                        &paths,
                        super::writeback::RUN_STOPPED,
                    ));
                    part.changes.apply.clear();
                }
            }
            let (report, at_view) = active.finish(
                &ctx.vault_root,
                &work,
                &write_grants,
                apply && !stopped,
                &|paths| {
                    ctx.secrets
                        .map(|a| a.before_vault_writes(paths))
                        .unwrap_or_default()
                },
                &|bytes| scrub.contains(bytes),
                skill_part.as_ref(),
                &linked,
            );
            // what the layer changed at the skill's vault path is not the skill's (a script that
            // removed the view and wrote there): said in its own line
            skill_at_view = at_view;
            Some(report.scrubbed(&|t| scrub.text(t)))
        } else {
            // a timed-out or stopped skill run keeps none of its data changes, and says so
            if let Some(part) = skill_part.as_ref().filter(|p| !p.changes.apply.is_empty()) {
                let paths: Vec<String> =
                    part.changes.apply.iter().map(|(p, _)| p.clone()).collect();
                skill_data_note = Some(super::writeback::data_not_kept_note(
                    &paths,
                    super::writeback::RUN_STOPPED,
                ));
            }
            // a run that had no vault path to write has nothing to say about the vault
            (!write_grants.is_empty())
                .then(|| super::writeback::WriteReport::nothing(super::writeback::TIMED_OUT))
        };
        log::info!(
        "python run: sandbox={} toolchain={} deps={} files={} secrets={} grants={} writable_grants={} exit={:?} timed_out={} ms={}",
        ctx.sandbox.name(),
        match chosen {
            Toolchain::Uv(_) => "uv",
            Toolchain::Python(_) => "python",
        },
        requirements.len(),
        staged.len(),
        values.0.len(),
        grants.len(),
        grants.iter().filter(|g| g.writable()).count(),
        done.output.code,
        done.timed_out,
        duration.as_millis()
    );
        let [out, err] = &done.raw;
        let (stdout, stderr) = if scrub.is_idle() {
            (done.output.stdout.clone(), done.output.stderr.clone())
        } else {
            (scrub.stream(out), scrub.stream(err))
        };
        let failed = !done.timed_out && done.output.code != Some(0);
        let hint = if staged_root.is_some() {
            // the hints name the vault and `files=`, which such a run has neither of
            None
        } else if failed && !binds_tmp && missed_the_machine_tmp(&stderr) {
            // before the home folder's: a script's own path is under the home folder too
            Some(TMP_HINT)
        } else if grants.is_empty()
            && failed
            && missed_a_home_path(&stderr, ctx.home.as_deref(), &work.dir)
        {
            Some(PATHS_HINT)
        } else {
            // a script written for the old `vault/<path>` layout
            (failed && names_vault_prefix(&stderr)).then_some(VAULT_PREFIX_HINT)
        };
        let secret_files = scan_secrets();
        Ok(Report {
            exit: done.output.code,
            timed_out: done.timed_out,
            timeout: req.timeout,
            timeout_raise: req.timeout_raise.clone(),
            duration,
            stdout,
            stderr,
            cut: done.cut,
            installed,
            hint,
            writes,
            root,
            notes: {
                let mut notes = Vec::new();
                if let Some(line) = &tmp_refused {
                    notes.push(line.clone());
                }
                if unswept.load(std::sync::atomic::Ordering::SeqCst) {
                    notes.push(unswept_note(chat_tmp.is_some()));
                }
                if secret_files.removed > 0 {
                    notes.push(format!(
                        "{} file(s) holding a secret's value (or unreadable) removed from this chat's temp folder",
                        secret_files.removed
                    ));
                }
                if secret_files.clear_failed {
                    notes.push(
                        "this chat's temp folder could not be fully checked for the secret or cleared, so it is closed to reads for the rest of this chat"
                            .into(),
                    );
                }
                if secret_files.cleared {
                    notes.push(
                        "this chat's temp folder could not be fully checked for the secret, so everything in it was removed"
                            .into(),
                    );
                }
                // what the chat's temp folder hides is counted, never named
                if let Some(n) = chat_tmp.as_ref().map(|t| t.hidden.len()).filter(|n| *n > 0) {
                    notes.push(format!(
                        "{n} of this chat's temp files not readable in this run (a hard link)"
                    ));
                }
                if degraded.is_none() && !ignored.is_empty() {
                    notes.push(scrub.text(&super::writeback::ignored_note(&ignored)));
                }
                // the vault could not be given a layer on this machine (the probe said so): the
                // older rules applied, and the real cause is named
                if let (false, Some(cause), None) = (layered, &ctx.layer_cause, staged_root) {
                    notes.push(scrub.text(&super::writeback::older_rules_note(cause)));
                }
                // a skill's folder is read-only in its run: what the run changed of it is said,
                // so a script that updates its own files does not look like it worked
                skill_read_only.sort();
                skill_read_only.dedup();
                if !skill_read_only.is_empty() {
                    notes.push(scrub.text(&super::writeback::skill_folder_note(
                        &skill_read_only,
                        data_view.is_some(),
                    )));
                }
                if !skill_at_view.is_empty() {
                    notes.push(scrub.text(&super::writeback::skill_view_note(&skill_at_view)));
                }
                if let Some(note) = &skill_data_note {
                    notes.push(scrub.text(note));
                }
                if view_missing {
                    notes.push(super::writeback::NO_SKILL_VIEW.to_string());
                }
                if let Some(why) = &reach_refused {
                    notes.push(scrub.text(&format!(
                        "this chat's saved tool results are not readable in this run: {why}"
                    )));
                }
                // what the reach hides is counted, never named
                if let Some(n) = reach.as_ref().map(|g| g.hidden.len()).filter(|n| *n > 0) {
                    notes.push(format!(
                        "{n} of this chat's saved tool results not readable in this run (a secret's name, or a hard link)"
                    ));
                }
                notes
            },
        })
    };
    let outcome = launch();
    // an error or a stop returns before the scan above: it runs now, and only then the folder reads
    scan_secrets();
    if let Some(run) = &secret_run {
        run.settle();
    }
    outcome.map_err(|e| e.scrubbed(&scrub))
}

#[cfg(test)]
mod applies_tests {
    use super::applies;

    #[test]
    fn only_a_real_exit_code_is_an_ending_by_itself() {
        assert!(applies(false, Some(0), false));
        assert!(applies(false, Some(137), false));
        // bubblewrap reports a killed child as 128 + signal: not an ending by itself
        assert!(!applies(false, Some(137), true));
        assert!(applies(false, Some(3), true));
        assert!(!applies(true, Some(0), false));
        assert!(!applies(false, None, false));
    }
}

#[cfg(test)]
mod timed_out_tests {
    use super::Report;
    use std::time::Duration;

    fn timed_out(secs: u64, raise: Option<&str>) -> String {
        Report {
            exit: None,
            timed_out: true,
            timeout: Duration::from_secs(secs),
            timeout_raise: raise.map(str::to_string),
            duration: Duration::from_secs(secs),
            stdout: String::new(),
            stderr: String::new(),
            cut: 0,
            installed: None,
            hint: None,
            writes: None,
            notes: Vec::new(),
            root: None,
        }
        .render()
    }

    /// The answer of a run that ran out of time names the limit that applied and how to give a
    /// longer one, with the most from the one constant: the caller's own way (`timeout_raise`), else
    /// `timeout=`; at the most, it says so and offers nothing. It names no tool of a feature itself.
    #[test]
    fn a_timed_out_run_names_its_limit_and_how_to_raise_it() {
        let max = crate::pysandbox::MAX_TIMEOUT_SECS;
        let call = timed_out(30, None);
        assert!(
            call.starts_with("timed out after 30 s and was stopped"),
            "{call}"
        );
        assert!(
            call.contains("from timeout= (at most") && call.contains(&format!("{max} s")),
            "{call}"
        );
        let other = timed_out(30, Some("other_tool limit="));
        assert!(other.contains("from other_tool limit= (at most"), "{other}");
        for raise in [None, Some("x=")] {
            let most = timed_out(max, raise);
            assert!(
                most.contains(&format!("{max} s is the most a run may take")),
                "{most}"
            );
            assert!(!most.contains("gets it from"), "{most}");
        }
    }
}

/// The run's result text is one shape with two readers: this renderer and the agent pane's
/// sections (`features/agent/web/lib/run-report.ts`), pinned by `shared/run-report-vectors.json`.
#[cfg(test)]
mod report_vectors {
    use super::super::writeback::{Kind, WriteReport};
    use super::Report;
    use serde::Deserialize;
    use std::time::Duration;

    #[derive(Deserialize, Default)]
    #[serde(default, rename_all = "camelCase")]
    struct Writes {
        written: Vec<(String, String)>,
        refused: Vec<(String, String)>,
        discarded: Vec<(String, String)>,
        conflicts: Vec<String>,
        nothing: Option<String>,
    }

    #[derive(Deserialize, Default)]
    #[serde(default, rename_all = "camelCase")]
    struct Given {
        exit: Option<i32>,
        timed_out: bool,
        timeout_s: u64,
        timeout_raise: Option<String>,
        duration_ms: u64,
        installed_ms: Option<u64>,
        stdout: String,
        stderr: String,
        cut: u64,
        hint: Option<String>,
        notes: Vec<String>,
        writes: Option<Writes>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        report: Option<Given>,
        text: String,
    }

    fn report_of(g: Given) -> Report {
        Report {
            exit: g.exit,
            timed_out: g.timed_out,
            timeout: Duration::from_secs(g.timeout_s),
            timeout_raise: g.timeout_raise,
            duration: Duration::from_millis(g.duration_ms),
            stdout: g.stdout,
            stderr: g.stderr,
            cut: g.cut,
            installed: g.installed_ms.map(Duration::from_millis),
            hint: g.hint.map(|h| &*Box::leak(h.into_boxed_str())),
            writes: g.writes.map(|w| WriteReport {
                written: w
                    .written
                    .into_iter()
                    .map(|(path, kind)| {
                        let kind = match kind.as_str() {
                            "created" => Kind::Created,
                            "modified" => Kind::Modified,
                            _ => Kind::Deleted,
                        };
                        (path, kind)
                    })
                    .collect(),
                refused: w.refused,
                discarded: w.discarded,
                conflicts: w.conflicts,
                nothing: w.nothing,
            }),
            notes: g.notes,
            root: None,
        }
    }

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../shared/run-report-vectors.json"))
            .expect("the vectors are JSON")
    }

    /// The lines a run adds to its report are the ones the vectors pin (both readers agree on them).
    #[test]
    fn the_notes_a_run_adds_for_the_temp_folder_are_in_the_vectors() {
        let all = vectors().to_string();
        for line in [
            super::unswept_note(true),
            super::unswept_note(false),
            super::TAINTED_TMP_NOTE.to_string(),
            format!(
                "this chat's temp folder is not this run's, so its temp is its own: {}",
                super::NO_SURVIVOR_GUARD
            ),
        ] {
            assert!(all.contains(&format!("note: {line}")), "{line}");
        }
        for line in [
            "file(s) holding a secret's value (or unreadable) removed from this chat's temp folder",
            "this chat's temp folder could not be fully checked for the secret, so everything in it was removed",
        ] {
            assert!(all.contains(line), "{line}");
        }
    }

    #[test]
    fn the_run_report_vectors_are_what_render_writes() {
        let v = vectors();
        let cases: Vec<Case> = serde_json::from_value(v["cases"].clone()).expect("cases");
        let mut rendered = 0;
        for c in cases {
            if let Some(given) = c.report {
                assert_eq!(report_of(given).render(), c.text, "{}", c.name);
                rendered += 1;
            }
        }
        assert!(rendered >= 8, "{rendered}");
    }
}
