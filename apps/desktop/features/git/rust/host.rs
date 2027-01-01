//! The feature on a headless host (ADR 2026-12-30 "make the host feature plan complete", decisions 6
//! and 8): the control commands `git.status`, `git.setup`, `git.sync` and `git.remote.remove`; SSH and
//! `git.ssh.prepare` are in `host_ssh.rs`. There is no window and no page, so what the desktop's
//! settings do by a click is asked here, and every answer is the status. What takes time (a clone, the
//! first version, a sync) runs on a thread of the feature's scope: a call only starts it. The engine is
//! `crate::git::host`.

use super::host_ssh::{self, Before, Way};
use super::runtime::{self, Needs, Vaults};
use super::sync::{self, Mode, Ran, Skip};
use crate::control::protocol::{
    ControlArgs, GitSetupArgs, GitSshPrepareArgs, HostGitKind, HostGitStatus, HostGitStep,
};
use crate::features::scope::Spawner;
use crate::features::Host;
use crate::git::host::{self as engine, Next};
use crate::git::location::{self, Decided};
use crate::git::transport::{self, Exec};
use crate::git::{self, conflicts, remote_url, ssh};
use crate::ipc::protocol::{ErrorCode, IpcError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long a call waits for a commit that holds the repository, well inside a call's 10 seconds.
const LOCK_WAIT: Duration = Duration::from_secs(4);
/// The most of a name read from somebody's clone that is shown.
const MAX_SHOWN: usize = 200;

/// The host's one vault, as the window it is open in.
fn vault_of(host: &dyn Host) -> Option<(String, PathBuf)> {
    let (label, root) = host.open_windows().into_iter().next()?;
    Some((label, root.canonicalize().ok()?))
}

pub(super) fn control(
    host: &dyn Host,
    command: &str,
    args: &ControlArgs,
) -> Option<Result<serde_json::Value, IpcError>> {
    let done = match (command, args) {
        ("git.status", _) => Ok(()),
        ("git.setup", ControlArgs::Json(args)) => {
            serde_json::from_value::<GitSetupArgs>(args.clone())
                .map_err(|_| refused("the setup could not be read"))
                .and_then(|args| setup(host, &args))
        }
        ("git.ssh.prepare", ControlArgs::Json(args)) => {
            serde_json::from_value::<GitSshPrepareArgs>(args.clone())
                .map_err(|_| refused("the SSH setup could not be read"))
                .and_then(|args| host_ssh::prepare(host, &args))
        }
        ("git.sync", _) => sync_now(host),
        ("git.remote.remove", _) => remove_remote(host),
        _ => return None,
    };
    Some(done.and_then(|()| {
        serde_json::to_value(status(host))
            .map_err(|_| IpcError::new(ErrorCode::Internal, "the git status could not be written"))
    }))
}

/// What was asked for cannot be, in one line.
pub(super) fn refused(line: impl Into<String>) -> IpcError {
    IpcError::invalid_args(line)
}

/// It can, but not now.
pub(super) fn not_now(line: impl Into<String>) -> IpcError {
    IpcError::new(ErrorCode::Unavailable, line)
}

/// The vault and the running feature, or why there is none.
pub(super) fn running(host: &dyn Host) -> Result<(Arc<Vaults>, String, PathBuf), IpcError> {
    let v = runtime::vaults(host)
        .filter(|v| !v.stopped())
        .ok_or_else(|| IpcError::new(ErrorCode::FeatureOff, Skip::Stopped.line()))?;
    let (label, root) = vault_of(host).ok_or_else(|| not_now("The vault is not open"))?;
    Ok((v, label, root))
}

fn setup(host: &dyn Host, args: &GitSetupArgs) -> Result<(), IpcError> {
    let (v, label, root) = running(host)?;
    if !v.begin_sync(&label) {
        return Err(not_now(Skip::Busy.line()));
    }
    let want = |token_for_url| engine::Setup {
        url: args.url.as_deref().map(str::trim).filter(|u| !u.is_empty()),
        name: args.name.as_deref(),
        email: args.email.as_deref(),
        token_for_url,
    };
    let lock = v.write_lock(&root);
    let next = match lock.try_lock_for(LOCK_WAIT) {
        Some(_write) => host_ssh::way(host, &root, args).and_then(|way| {
            let way = way.map(|w| w.with_new_token(host, &root));
            let before = Before::of(&root, way.as_ref());
            // the token there is is for its own host until the new one takes over
            let new = way.as_ref().is_some_and(Way::has_new_token);
            let next = engine::setup(&root, &want(args.token_for_url && !new))
                .map_err(|e| refused(e.line))?;
            way.as_ref().map_or(Ok(()), |w| w.begin(host, &root))?;
            Ok((next, way, before))
        }),
        None => Err(not_now(Skip::Busy.line())),
    };
    v.identity.forget(&root);
    let (next, way, before) = match next {
        Ok((next, way, before)) if next != Next::Shown => (next, way, before),
        other => {
            v.end_sync(&label, |_| {});
            if other.is_ok() {
                log::info!(target: "git", "git: {}", engine::ONLY_SHOWN);
            }
            return other.map(|_| ());
        }
    };
    log::info!(target: "git", "git: version history set up");
    v.set_error(&label, None);
    match way.is_some() {
        true => v.start_clean(&label),
        false => v.forget_failure(&label),
    }
    begun(host, &v, &label, move |host, label| {
        // the history of what is here is made first: it needs no remote
        let made = next == Next::Clone || runtime::first_version(host, label);
        let Some(v) = runtime::vaults(host) else {
            return;
        };
        // no sync of a vault whose first version failed: the status says why
        if !made {
            return sync::ended(host, &v, label);
        }
        let undo = match before {
            Some(before) => Undo::Way(Box::new(before)),
            None => Undo::Clone,
        };
        if !reached(host, &v, label, way.as_ref(), undo) {
            return;
        }
        match next {
            Next::Clone => sync::clone(host, label),
            _ => sync::go_on(host, label),
        }
    })
}

/// What becomes of a setup whose remote cannot be reached.
enum Undo {
    /// The way that worked before it is the one again.
    Way(Box<Before>),
    /// A vault that was to be cloned is as it was before.
    Clone,
    /// The same of a clone that goes on after a start, except that it stays one, and is tried again,
    /// when what failed passes by itself: nobody is there to set it up again.
    CloneAgain,
}

/// Can the remote be read and written the way it was set up? When not, the sync that was begun is over,
/// with why, and `undo` is done.
fn reached(host: &dyn Host, v: &Vaults, label: &str, way: Option<&Way>, undo: Undo) -> bool {
    let (Some(way), Some(root)) = (way, v.root_of(label)) else {
        return true;
    };
    let Err(mut e) = way.check(host, v, label, &root) else {
        v.step(host, label, HostGitStep::Sync);
        return true;
    };
    log::warn!(target: "git", "git: the remote was not reached: {}", e.kind.name());
    let mut kept = false;
    let lock = v.write_lock(&root);
    let write = lock.lock();
    match undo {
        Undo::Way(before) => match before.restore(&root) {
            Ok(()) => {
                kept = true;
                e.line = before.line(&e, way);
                if !before.shows(way) {
                    // it is not about the way that is there
                    e.kind = transport::Kind::Other;
                }
            }
            Err(e) => {
                log::warn!(target: "git", "git: the remote before was not put back: {}", e.kind.name())
            }
        },
        _ if !git::state::cloning(&root) => {}
        Undo::CloneAgain if engine::passes(e.kind) => v.clone_later(label),
        // (a stop of the host: the next start goes on)
        _ if e.kind == transport::Kind::Cancelled => {}
        _ => {
            if let Err(e) = engine::not_cloned(&root) {
                log::warn!(target: "git", "git: a setup was not all taken back: {}", e.kind());
            }
            v.identity.forget(&root);
        }
    }
    drop(write);
    let e = git::sync::Error::Transport(e);
    let needs = match (kept, v.record_of(label).needs) {
        (true, before) => before,
        (false, before) => sync::needs_after(&e, before),
    };
    v.end_sync(label, |r| {
        r.failure = Some(sync::failure(&e));
        r.needs = needs;
    });
    runtime::attend(host, v, &root, needs);
    runtime::announce_changed(host, label);
    false
}

/// Does what takes time (`work`) on a thread of the feature. The caller has begun the sync
/// ([`Vaults::begin_sync`]), so that a second call is refused and the status says so at once.
pub(super) fn begun(
    host: &dyn Host,
    v: &Vaults,
    label: &str,
    work: impl FnOnce(&dyn Host, &str) + Send + 'static,
) -> Result<(), IpcError> {
    let failed = |v: &Vaults| {
        v.end_sync(label, |_| {});
        not_now("Could not start")
    };
    let scope = sync::scope_of(host).ok_or_else(|| failed(v))?;
    let (handle, name) = (host.clone_host(), label.to_string());
    scope
        .spawn("git-control", move |_| work(&*handle, &name))
        .map_err(|_| failed(v))
}

/// A clone the last run of the host did not finish goes on when the vault opens. On a desktop there is
/// none ([`location::Location::takes_clone`]).
pub(super) fn resume(host: &dyn Host, v: &Vaults, label: &str, root: &Path) {
    let goes_on = location::of(root).takes_clone() && git::state::cloning(root);
    if goes_on && v.begin_sync(label) {
        let way = Way::resumed(root);
        let work = move |host: &dyn Host, label: &str| {
            let reached = |v: Arc<Vaults>| reached(host, &v, label, way.as_ref(), Undo::CloneAgain);
            if runtime::vaults(host).is_some_and(reached) {
                sync::clone_again(host, label);
            }
        };
        if let Err(e) = begun(host, v, label, work) {
            log::warn!(target: "git", "git: the clone did not go on: {}", e.message);
        }
    }
}

fn sync_now(host: &dyn Host) -> Result<(), IpcError> {
    let (v, label, root) = running(host)?;
    if !sync::ready(&root, true) {
        let line = match location::decided(&root) {
            Some(Decided::Clone) => engine::ONLY_SHOWN.to_string(),
            _ => match git::operation(&root) {
                Some(op) => format!("Cannot sync now: {}", op.label()),
                None if host_ssh::waits(&root) => "Add the deploy key first".into(),
                None => "Add a remote to sync".into(),
            },
        };
        return Err(not_now(line));
    }
    match v.begin_sync(&label) {
        true => begun(host, &v, &label, sync::go_on),
        // the one that runs is as good
        false => Ok(()),
    }
}

fn remove_remote(host: &dyn Host) -> Result<(), IpcError> {
    let (v, label, root) = running(host)?;
    // a sync lets the repository go while a large file is on its way, and still needs its remote
    if !v.begin_sync(&label) {
        return Err(not_now(Skip::Busy.line()));
    }
    let lock = v.write_lock(&root);
    let removed = match lock.try_lock_for(LOCK_WAIT) {
        // a key can wait for a history that is not there yet
        Some(_write) if !location::of(&root).exists() => Ok(()),
        Some(_write) => git::config_write::remove_remote(&root, transport::REMOTE)
            .map_err(|e| refused(runtime::error_line(&e))),
        None => Err(not_now(Skip::Busy.line())),
    };
    if removed.is_ok() {
        host_ssh::forget(host, &root);
        host_ssh::forget_new_token(host);
        v.start_clean(&label);
        log::info!(target: "git", "git: remote unlinked");
    }
    sync::ended(host, &v, &label);
    removed?;
    runtime::attend(host, &v, &root, Needs::default());
    Ok(())
}

/// Text out of a clone's own files, which the agent can write: one short line of it.
fn shown(text: String) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    text.chars().take(MAX_SHOWN).collect()
}

/// The status; also with the feature off, from what the host's folder and the vault say. It reads no
/// note and compares none, so a large vault answers in the time of a small one.
pub(super) fn status(host: &dyn Host) -> HostGitStatus {
    let Some((label, root)) = vault_of(host) else {
        return HostGitStatus::default();
    };
    let kind = match location::decided(&root) {
        None => HostGitKind::NotSetUp,
        Some(Decided::Private) => HostGitKind::Private,
        Some(Decided::Clone) => HostGitKind::Clone,
    };
    let v = runtime::vaults(host);
    let record = v.as_ref().map(|v| v.record_of(&label)).unwrap_or_default();
    // (also with the feature off, whose scope runs nothing)
    let exec = sync::exec_of(host).unwrap_or_else(|| Exec::new(Spawner::detached()));
    let failure = v.as_ref().and_then(|v| v.failure_of(&label));
    let remote = git::sync::remote_info(&root);
    let named = || {
        git::Repo::open(&root)
            .ok()
            .flatten()
            .is_some_and(|r| r.identities().is_ok())
    };
    HostGitStatus {
        kind,
        remote: remote.url.as_deref().map(remote_url::display).map(shown),
        branch: remote.branch.map(shown),
        ahead: remote.ahead as u32,
        behind: remote.behind as u32,
        last_sync: record.last_at.map(|t| t as f64),
        cloning: kind == HostGitKind::Private && git::state::cloning(&root),
        syncing: record.syncing,
        step: record.step,
        error_kind: record.failure.as_ref().map(|f| f.kind.to_string()),
        error: record
            .failure
            .map(|f| f.line)
            .or_else(|| failure.map(|e| e.line)),
        auth: host_ssh::auth(&root).filter(|_| kind == HostGitKind::Private),
        ssh: host_ssh::status(&root),
        ssh_ready: Some(ssh::ready(&exec, &root)),
        key_file: ssh::mounted(&root).is_some(),
        conflicts: conflicts::read(&root).map_or(0, |b| b.files.len() as u32),
        identity_error: kind != HostGitKind::Clone && !named(),
        attention: engine::attention(&root, v.map_or(0, |v| v.kept_out(&label))),
    }
}

/// `git:sync` for an agent of the host: there is no window to ask, so the run is this feature's.
pub(super) fn sync_for_agent(host: &dyn Host, root: &Path) -> super::ipc::SyncReply {
    let label = vault_of(host)
        .filter(|(_, r)| Some(r) == root.canonicalize().ok().as_ref())
        .map(|(label, _)| label);
    let Some(label) = label else {
        return Default::default();
    };
    if !sync::ready(root, true) {
        // without a remote it saves a version, as everywhere
        return match runtime::commit_user_now(host, &label) {
            Ok(_) => super::ipc::SyncReply {
                open: true,
                ..Default::default()
            },
            Err(e) => super::ipc::SyncReply::failed(runtime::error_line(&e)),
        };
    }
    match sync::run(host, &label, Mode::Manual) {
        Ran::Skipped(skip) => super::ipc::SyncReply::failed(skip.line().into()),
        Ran::Done(Err(e)) => super::ipc::SyncReply::failed(e.line),
        Ran::Done(Ok(())) => {
            let record = runtime::vaults(host).map(|v| v.record_of(&label));
            let info = git::sync::remote_info(root);
            super::ipc::SyncReply {
                open: true,
                pushed: record.as_ref().map(|r| r.pushed as u64),
                pulled: record.as_ref().map(|r| r.pulled as u64),
                conflicted: conflicts::paths(root).ok(),
                ahead: Some(info.ahead as u64),
                behind: Some(info.behind as u64),
                error: None,
            }
        }
    }
}

/// `git:resolve` for an agent of the host, as the merge view's own buttons do it.
pub(super) fn resolve_for_agent(
    host: &dyn Host,
    root: &Path,
    args: &super::ipc::ResolveArgs,
) -> super::ipc::ResolveReply {
    let label = vault_of(host).filter(|(_, r)| Some(r) == root.canonicalize().ok().as_ref());
    let Some((label, _)) = label else {
        return Default::default();
    };
    super::ipc::ResolveReply {
        open: true,
        error: super::commands::take_side(host, &label, &args.path, &args.take)
            .err()
            .map(|e| e.to_string()),
    }
}

/// `writer git:*` in the agent's shell on a server: that process is kept from the
/// host's own folder, where the history is. The tools run in the host.
pub(super) fn shell_gate(env: &crate::cli::Env) -> Option<String> {
    let away = env.host == crate::features::HostKind::Host && !env.in_app();
    away.then(|| "the version history is the server's own; use Writer's tools for this".into())
}
