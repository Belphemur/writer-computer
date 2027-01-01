//! A server's remote and how it is reached (ADR 2026-12-30 "sync a server's vault over SSH with a deploy
//! key"): `git.ssh.prepare`, what `git.setup` says of a key and of host keys, and the check before the
//! first sync. The keys are in the host's secret store; the engine is `crate::git::ssh`. No reply, line
//! or log here has a private half.

use super::host::{begun, not_now, refused, running};
use super::runtime::{self, Vaults};
use super::sync::{self, Skip};
use crate::control::protocol::{
    GitAuth, GitKeySource, GitSetupArgs, GitSshPrepareArgs, HostGitHostKey, HostGitKey, HostGitSsh,
    HostGitStep,
};
use crate::error::AppError;
use crate::features::secrets::{self, SecretValue};
use crate::features::Host;
use crate::git::host::{self as engine_host, Route, ONLY_SHOWN};
use crate::git::location::{self, Decided};
use crate::git::remote_url::{self, RemoteUrl, Scheme};
use crate::git::ssh::{self, Key, Known, Slot};
use crate::git::transport::{self, Access, Exec, Helper, Source, Transport, TransportError};
use crate::git::{config_write, forge_hosts, state, sync as engine, vouch};
use crate::ipc::protocol::IpcError;
use std::path::Path;

/// How a remote is reached.
#[derive(Debug, Clone)]
pub(super) struct Way {
    url: RemoteUrl,
    /// The key of an SSH remote.
    slot: Option<Slot>,
    host_keys: Vec<String>,
    /// This key was already seen to open this repository.
    works: bool,
    new_token: NewToken,
}

/// The token that was entered for this setup and is to take the place of the one there is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewToken {
    None,
    /// No remote works with the one there is: it takes over at once.
    Now,
    /// The one there is opens a remote that works: it stays until the new one was seen to work.
    Checked,
}

/// The way to a remote that worked, for when the one that was to take its place does not.
#[derive(Debug, Clone)]
pub(super) struct Before {
    route: Route,
    known: Known,
}

impl Before {
    /// The way there is, when `next` leads to another address, or has another token, and this one
    /// worked.
    pub(super) fn of(root: &Path, next: Option<&Way>) -> Option<Before> {
        let (route, next) = (engine_host::route(root)?, next?);
        let same = next.url.text() == route.url && next.new_token != NewToken::Checked;
        if same || waits(root) {
            return None;
        }
        let known = Known::read(root).ok()?;
        Some(Before { route, known })
    }

    /// Puts it back, with everything the other way needs to be tried again. The caller holds the
    /// repository's write lock.
    pub(super) fn restore(&self, root: &Path) -> Result<(), TransportError> {
        engine_host::restore(root, &self.route)?;
        Known::update(root, |k| *k = self.known.clone()).map(drop)
    }

    /// What is said of the failure `e` of the other `way`.
    pub(super) fn line(&self, e: &TransportError, way: &Way) -> String {
        if self.route.url == way.url.text() {
            return e.line.clone();
        }
        let kept = remote_url::display(&self.route.url);
        format!("{}. The remote is still {kept}.", e.line)
    }

    /// Is the SSH setup that is shown still the one of `way`, whose key can be added and tried again?
    pub(super) fn shows(&self, way: &Way) -> bool {
        self.known.url.as_deref() == Some(way.url.text())
    }
}

fn told(e: TransportError) -> IpcError {
    refused(e.line)
}

/// The remote there is.
fn remote(root: &Path) -> Option<RemoteUrl> {
    let url = config_write::remote_url(root, transport::REMOTE).ok()??;
    RemoteUrl::read(&url)
}

/// Is the remote of a server's vault reached over SSH?
pub(super) fn over_ssh(root: &Path) -> bool {
    location::hosted(root) && remote(root).is_some_and(|u| u.scheme == Scheme::Ssh)
}

/// An SSH remote whose key was not yet seen to read and write: nothing syncs with it by itself.
pub(super) fn waits(root: &Path) -> bool {
    over_ssh(root) && !Known::read(root).is_ok_and(|k| k.verified)
}

/// What `git.setup` asks for beyond a name: `None` when it says nothing of the remote. Everything is
/// checked, nothing is written.
pub(super) fn way(
    host: &dyn Host,
    root: &Path,
    args: &GitSetupArgs,
) -> Result<Option<Way>, IpcError> {
    let given = args.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let asks =
        given.is_some() || args.auth.is_some() || args.token_for_url || !args.host_keys.is_empty();
    if !asks || location::decided(root) == Some(Decided::Clone) {
        return Ok(None);
    }
    let url = match given {
        Some(url) => Some(transport::check_host_url(root, url).map_err(told)?),
        None => remote(root),
    };
    let Some(url) = url else { return Ok(None) };
    let known = Known::read(root).map_err(told)?;
    let auth = args.auth.unwrap_or(match (url.scheme, known.in_use) {
        (Scheme::Ssh, Some(Slot::Mounted)) => GitAuth::MountedKey,
        (Scheme::Ssh, _) => GitAuth::DeployKey,
        _ => GitAuth::Token,
    });
    let slot = match (auth, url.scheme == Scheme::Ssh) {
        (GitAuth::Token, false) => None,
        (GitAuth::Token, true) => return Err(refused("A token needs an https:// address")),
        (_, false) => return Err(refused("A deploy key needs a git@ address")),
        (GitAuth::DeployKey, true) => Some(known.deploy_key_for(&url).map_err(told)?),
        (GitAuth::MountedKey, true) => {
            ssh::check_mounted(root, sync::agents_confined(host)).map_err(told)?;
            let read = known.keys.contains_key(&Slot::Mounted);
            let slot = read.then_some(Slot::Mounted);
            Some(slot.ok_or_else(|| refused(ssh::NO_KEY_FILE))?)
        }
    };
    let same = |r: RemoteUrl| r.scheme == Scheme::Ssh && r.repo_id() == url.repo_id();
    let works = known.verified && known.in_use == slot && remote(root).is_some_and(same);
    let way = Way {
        url,
        slot,
        host_keys: args.host_keys.clone(),
        works,
        new_token: NewToken::None,
    };
    way.accept(known)?;
    Ok(Some(way))
}

impl Way {
    /// With the token that waits in the store, if there is one.
    pub(super) fn with_new_token(mut self, host: &dyn Host, root: &Path) -> Way {
        if self.slot.is_none() && stored(host, vouch::NEXT_TOKEN).is_ok_and(|t| t.is_some()) {
            let works =
                engine_host::route(root).is_some_and(|r| remote_url::https_host(&r.url).is_some());
            self.new_token = match works {
                true => NewToken::Checked,
                false => NewToken::Now,
            };
        }
        self
    }

    /// Does this setup bring a token? The one there is stays bound to its own host then.
    pub(super) fn has_new_token(&self) -> bool {
        self.new_token != NewToken::None
    }

    /// The token in use is for the host it was given for: a setup for another one brings its own.
    pub(super) fn asks_token(&self, root: &Path) -> Result<(), IpcError> {
        let (had, wants) = (state::token_host(root), self.url.https_host());
        match (had, wants) {
            (Some(had), Some(wants)) if !self.has_new_token() && had != wants => {
                Err(refused(format!("Enter a token for {wants}")))
            }
            _ => Ok(()),
        }
    }

    /// `new` is the token in use, for the host of this way. The token goes first: the one before is
    /// never for the new host.
    fn take_token(
        &self,
        host: &dyn Host,
        root: &Path,
        new: &SecretValue,
    ) -> Result<(), TransportError> {
        secrets::set_with(store(host)?, runtime::ID, vouch::TOKEN, new.expose())
            .map_err(|_| no_token())?;
        state::set_token_host(root, self.url.https_host().map(String::from))
            .map_err(|_| no_token())?;
        drop_waiting(host, new);
        Ok(())
    }

    /// `known` with the host keys this setup accepts, or the refusal: there are none yet, or not these.
    fn accept(&self, mut known: Known) -> Result<Known, IpcError> {
        if self.slot.is_none() {
            return Ok(known);
        }
        if !self.host_keys.is_empty() {
            known.accept(&self.url, &self.host_keys).map_err(told)?;
        } else if !known.host_accepted(&self.url) {
            return Err(refused("Accept the host key first"));
        }
        Ok(known)
    }

    /// The remote is `self`'s from here on.
    pub(super) fn begin(&self, host: &dyn Host, root: &Path) -> Result<(), IpcError> {
        let Some(slot) = self.slot else {
            // the SSH setup is no longer what is asked for: it is kept until the token is seen to
            // work, and not shown
            if Known::read(root).is_ok_and(|k| k.url.is_some()) {
                Known::update(root, |k| k.url = None).map_err(told)?;
            }
            if self.new_token == NewToken::Now {
                let new = waiting_token(host).map_err(told)?;
                self.take_token(host, root, &new).map_err(told)?;
            }
            return Ok(());
        };
        let accepted = self.accept(Known::read(root).map_err(told)?)?.accepted;
        Known::update(root, |k| {
            k.accepted = accepted;
            k.url = Some(self.url.text().to_string());
            // the key there is goes on with its own repository until the new one is seen to work
            let another = k.in_use.filter(|used| *used != slot);
            let opens = another.and_then(|used| k.keys.get(&used));
            let goes_on = k.verified && opens.is_some_and(|o| o.repo == self.url.repo_id());
            if goes_on {
                return;
            }
            // (a new key has the old one's place only once it works)
            if slot != Slot::Next || another.is_none() {
                k.in_use = Some(slot);
            }
            // (a check that gets no answer says nothing against a key that worked)
            k.verified = self.works;
        })
        .map(drop)
        .map_err(told)
    }

    /// The way of a setup that a stop of the host cut short before its check was over.
    pub(super) fn resumed(root: &Path) -> Option<Way> {
        let known = Known::read(root).ok()?;
        waits(root).then_some(())?;
        Some(Way {
            url: remote(root)?,
            slot: known.in_use,
            host_keys: Vec::new(),
            works: false,
            new_token: NewToken::None,
        })
    }

    /// Reads the remote and tries to write to it. When both can be, the key is the one in use, and
    /// what another way left is gone.
    pub(super) fn check(
        &self,
        host: &dyn Host,
        v: &Vaults,
        label: &str,
        root: &Path,
    ) -> Result<(), TransportError> {
        let stopped = || TransportError::line(Skip::Stopped.line());
        let mut exec = sync::exec_of(host)
            .ok_or_else(stopped)?
            .with_ssh_key(self.slot);
        let mut helper = sync::helper_for(host, root);
        // what is asked with here is what is taken or dropped below, whatever is entered meanwhile
        let checked = match self.new_token {
            NewToken::Checked => Some(waiting_token(host)?),
            NewToken::Now | NewToken::None => None,
        };
        if let Some(new) = &checked {
            let new = SecretValue::new(new.expose().to_string());
            exec = exec.with_vouch_ports(vouch::Ports::with_token(host, new));
            helper = std::env::current_exe().ok().map(|exe| Helper {
                exe,
                source: Source::Token,
                host: self.url.https_host().map(String::from),
            });
        }
        let step = |half| {
            let step = match half {
                Access::Read => HostGitStep::Read,
                Access::Write => HostGitStep::Write,
            };
            v.step(host, label, step);
        };
        Transport {
            exec: &exec,
            root,
            helper: helper.as_ref(),
            secrets: Vec::new(),
        }
        .check_access(&step)
        .map_err(|e| {
            // no other setup is to be tried with a login that was refused; any other failure, a 403
            // among them, says nothing of it, and it is there for another try
            if let Some(new) = checked.as_ref().filter(|_| e.login_refused()) {
                drop_waiting(host, new);
            }
            sync::said(e, root, helper.as_ref())
        })?;
        match self.slot {
            None => {
                if let Some(new) = &checked {
                    self.take_token(host, root, new)?;
                }
                forget(host, root);
                Ok(())
            }
            Some(slot) => self.keep(host, root, slot, &exec),
        }
    }

    fn keep(
        &self,
        host: &dyn Host,
        root: &Path,
        slot: Slot,
        exec: &Exec,
    ) -> Result<(), TransportError> {
        // a mounted key can be anybody's own: a forge that greets says whose
        let greets = forge_hosts::by_host(self.url.host()).is_some_and(|f| f.greets);
        let greeted = (slot == Slot::Mounted && greets)
            .then(|| exec.ssh_greeting(root, &self.url))
            .flatten();
        Known::update(root, |k| {
            if let Some(key) = k.keys.get_mut(&slot) {
                key.opens_account = greeted.is_some_and(|who| !who.contains('/'));
            }
            k.keys.retain(|s, _| *s == slot);
            k.in_use = Some(slot);
            k.verified = true;
        })?;
        match slot {
            Slot::Next => settle(host, root)?,
            Slot::Mounted => {
                drop_secret(host, Slot::Next);
                drop_secret(host, Slot::Made);
            }
            Slot::Made => drop_secret(host, Slot::Next),
        }
        Ok(())
    }
}

/// The new key that took over moves to where the server's key is. Each step leaves a whole pair in use
/// (`Known::in_use`), so one that a crash cut short is done again before the next key is made.
fn settle(host: &dyn Host, root: &Path) -> Result<(), TransportError> {
    if Known::read(root)?.in_use != Some(Slot::Next) {
        return Ok(());
    }
    let new = stored(host, secret(Slot::Next))?.ok_or_else(not_kept)?;
    save(host, Slot::Made, &new)?;
    Known::update(root, |k| {
        if let Some(next) = k.keys.remove(&Slot::Next) {
            k.keys.insert(Slot::Made, next);
        }
        k.in_use = Some(Slot::Made);
    })?;
    drop_secret(host, Slot::Next);
    Ok(())
}

// ---- the store ----------------------------------------------------------------------------------

fn not_kept() -> TransportError {
    TransportError::line("The server could not keep the key")
}

fn store(host: &dyn Host) -> Result<&crate::plugin_secrets::PluginSecrets, TransportError> {
    host.secrets().ok_or_else(not_kept)
}

fn stored(host: &dyn Host, name: &str) -> Result<Option<SecretValue>, TransportError> {
    secrets::secret_with(store(host)?, runtime::ID, name).map_err(|_| not_kept())
}

/// The name in the store of a key that the server made.
fn secret(slot: Slot) -> &'static str {
    slot.secret().unwrap_or_default()
}

fn save(host: &dyn Host, slot: Slot, key: &SecretValue) -> Result<(), TransportError> {
    secrets::set_with(store(host)?, runtime::ID, secret(slot), key.expose()).map_err(|_| not_kept())
}

fn drop_secret(host: &dyn Host, slot: Slot) {
    drop_named(host, secret(slot));
}

fn no_token() -> TransportError {
    TransportError::line("The server could not keep the token")
}

/// The token that is to take the place of the one in use.
fn waiting_token(host: &dyn Host) -> Result<SecretValue, TransportError> {
    stored(host, vouch::NEXT_TOKEN)?.ok_or_else(no_token)
}

/// The token that was to be the next one is not wanted any more, whichever it is.
pub(super) fn forget_new_token(host: &dyn Host) {
    drop_named(host, vouch::NEXT_TOKEN);
}

/// `token` waits no longer: it was taken or refused. One that was entered since goes on waiting.
fn drop_waiting(host: &dyn Host, token: &SecretValue) {
    let name = vouch::NEXT_TOKEN;
    dropped(
        name,
        store(host).map(|s| secrets::delete_value_with(s, runtime::ID, name, token)),
    );
}

fn drop_named(host: &dyn Host, name: &str) {
    dropped(
        name,
        store(host).map(|s| secrets::delete_with(s, runtime::ID, name)),
    );
}

fn dropped(name: &str, done: Result<Result<(), AppError>, TransportError>) {
    if !matches!(done, Ok(Ok(()))) {
        log::warn!(target: "git", "git: {name} was not removed from the secret store");
    }
}

/// Forgets every key and host key: another way is in use, or none.
pub(super) fn forget(host: &dyn Host, root: &Path) {
    if !Known::read(root).is_ok_and(|k| k == Known::default()) {
        drop_secret(host, Slot::Made);
        drop_secret(host, Slot::Next);
    }
    if let Err(e) = Known::remove(root) {
        log::warn!(target: "git", "git: the SSH setup was not removed: {}", e.kind());
    }
}

// ---- git.ssh.prepare ----------------------------------------------------------------------------

/// Makes the key when it is the server's and there is none for this repository, reads the mounted one,
/// and asks the host for its keys. The answer comes at once, and `git.status` says how it goes.
pub(super) fn prepare(host: &dyn Host, args: &GitSshPrepareArgs) -> Result<(), IpcError> {
    let (v, label, root) = running(host)?;
    let url = RemoteUrl::for_server(&args.url).map_err(refused)?;
    if url.scheme != Scheme::Ssh {
        return Err(refused("A deploy key needs a git@ address"));
    }
    let exec = sync::exec_of(host).ok_or_else(|| not_now(Skip::Stopped.line()))?;
    if !ssh::ready(&exec, &root) {
        return Err(not_now(ssh::NO_SSH));
    }
    if args.key == GitKeySource::Mounted {
        ssh::check_mounted(&root, sync::agents_confined(host)).map_err(told)?;
    }
    if !v.begin_sync(&label) {
        return Err(not_now(Skip::Busy.line()));
    }
    let end = |e| {
        v.end_sync(&label, |_| {});
        Err(e)
    };
    match location::decide(&root) {
        Ok(Decided::Private) => {}
        Ok(Decided::Clone) => return end(refused(ONLY_SHOWN)),
        Err(_) => return end(refused("Could not read or write the server's own folder")),
    }
    v.forget_failure(&label);
    v.step(host, &label, HostGitStep::Key);
    let (source, new) = (args.key, args.new_key);
    begun(host, &v, &label, move |host, label| {
        let Some(v) = runtime::vaults(host) else {
            return;
        };
        let Some(root) = v.root_of(label) else { return };
        let scanning = || v.step(host, label, HostGitStep::HostKey);
        let done = prepare_now(host, (&root, &exec, &url), source, new, &scanning);
        let failed = done.err().map(|e| {
            log::warn!(target: "git", "git: preparing SSH stopped: {}", e.kind.name());
            sync::failure(&engine::Error::Transport(e))
        });
        v.end_sync(label, |r| r.failure = failed);
        runtime::announce_changed(host, label);
    })
}

/// Where a new key goes, `None` when the one there is does.
fn to_make(known: &Known, url: &RemoteUrl, new: bool) -> Option<Slot> {
    let repo = url.repo_id();
    let is_for = |slot| known.keys.get(&slot).is_some_and(|k| k.repo == repo);
    if is_for(Slot::Next) || (is_for(Slot::Made) && !new) {
        return None;
    }
    let works = known.in_use == Some(Slot::Made) && known.verified;
    Some(if works { Slot::Next } else { Slot::Made })
}

fn prepare_now(
    host: &dyn Host,
    at: (&Path, &Exec, &RemoteUrl),
    source: GitKeySource,
    new: bool,
    scanning: &dyn Fn(),
) -> Result<(), TransportError> {
    let (root, exec, url) = at;
    settle(host, root)?;
    let known = Known::read(root)?;
    let key = |public| Key {
        public,
        repo: url.repo_id(),
        opens_account: false,
    };
    let made = match source {
        GitKeySource::Mounted => Some((Slot::Mounted, key(ssh::inspect_mounted(exec, root)?))),
        GitKeySource::Made => match to_make(&known, url, new) {
            None => None,
            Some(slot) => {
                let (private, public) = ssh::make_key()?;
                save(host, slot, &private)?;
                log::info!(target: "git", "git: a deploy key was made");
                Some((slot, key(public)))
            }
        },
    };
    // the key in use goes on, and of the others only one that this request is about waits
    let stays = |slot: Slot, key: &Key| {
        let asked = (slot == Slot::Mounted) == (source == GitKeySource::Mounted);
        known.in_use == Some(slot) || (asked && key.repo == url.repo_id())
    };
    let mut gone = Vec::new();
    Known::update(root, |k| {
        k.url = Some(url.text().to_string());
        if let Some((slot, new)) = &made {
            // another file is mounted now: nothing is known of its key yet
            let other = k.keys.get(slot).is_some_and(|was| was.public != new.public);
            k.verified &= !(other && k.in_use == Some(*slot));
        }
        k.keys.extend(made);
        gone.extend(k.keys.extract_if(.., |slot, key| !stays(*slot, key)));
        // what an earlier scan of another host said is not of this one
        k.scanned.take_if(|s| !s.of(url));
    })?;
    for (slot, _) in gone.iter().filter(|(slot, _)| slot.secret().is_some()) {
        drop_secret(host, *slot);
    }
    scanning();
    let scanned = ssh::scan(exec, root, url)?;
    Known::update(root, |k| k.scanned = Some(scanned)).map(drop)
}

// ---- git.status ---------------------------------------------------------------------------------

/// How the remote there is is reached.
pub(super) fn auth(root: &Path) -> Option<GitAuth> {
    Some(match remote(root)?.scheme {
        Scheme::Ssh => match Known::read(root).ok()?.in_use {
            Some(Slot::Mounted) => GitAuth::MountedKey,
            _ => GitAuth::DeployKey,
        },
        _ => GitAuth::Token,
    })
}

/// The SSH setup, `None` when there is none.
pub(super) fn status(root: &Path) -> Option<HostGitSsh> {
    let known = Known::read(root).ok()?;
    let url = RemoteUrl::read(known.url.as_deref()?)?;
    let key = |slot: Slot| {
        known.keys.get(&slot).map(|k| HostGitKey {
            source: match slot {
                Slot::Mounted => GitKeySource::Mounted,
                _ => GitKeySource::Made,
            },
            public: k.public.clone(),
            fingerprint: k.fingerprint(),
            opens_account: k.opens_account,
        })
    };
    let scanned = known.scanned.iter().flat_map(|s| &s.keys);
    Some(HostGitSsh {
        url: url.text().to_string(),
        host: url.host().to_string(),
        port: url.ssh_port(),
        key: match known.in_use {
            Some(slot) => key(slot),
            None => key(Slot::Made).or_else(|| key(Slot::Mounted)),
        },
        next_key: known.in_use.filter(|s| *s != Slot::Next).and_then(|used| {
            let others = [Slot::Next, Slot::Made, Slot::Mounted];
            others.into_iter().filter(|s| *s != used).find_map(key)
        }),
        scanned: scanned
            .map(|k| HostGitHostKey {
                algorithm: k.algorithm().to_string(),
                fingerprint: k.fingerprint(),
            })
            .collect(),
        host_key_accepted: known.host_accepted(&url),
        verified: known.verified,
    })
}
