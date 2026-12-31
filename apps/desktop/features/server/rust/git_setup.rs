//! Git on a server, set up from here (`SPECs/git-sync-spec.md` "On a server", ADR 2026-12-30 "sync
//! a server's vault over SSH"). The server makes its key and does every run of Git; the desktop
//! offers the remote its own vault has, compares the host's keys with the ones the forge publishes,
//! and adds the public half of the key on the forge with the login the user has in `gh` or `fj`.
//! That login is read at the moment of use, goes to that forge, and never to the server.
//!
//! The vault's remote is read with the engine (`crate::git`), not through the `git` feature.

use super::commands::{
    app_data, ask_user, connections_of, io_err, question_about, stored_host, Target,
};
use super::connections::StopSignal;
use super::control::SHORT;
use super::questions::{self, Question};
use super::store::{self, DeployKey, HostRecord};
use crate::commands::blocking;
use crate::control::protocol::{
    GitAuth, GitKeySource, GitSetupArgs, GitSshPrepareArgs, HostGitKey, HostGitStatus,
};
use crate::error::AppError;
use crate::features::scope::Spawner;

use crate::git::deploy_keys::{self, ForgeRepo, Http, KeyError, Net};
use crate::git::forge_hosts::{self, Known, Trust};
use crate::git::remote_url::{RemoteUrl, Scheme};
use crate::git::transport::{Exec, REMOTE};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{Manager, Runtime};

/// How long an answer about a host is good for: a page asks each second while the server works, and
/// finding a forge starts `fj` and `gh`.
const REMEMBER: Duration = Duration::from_secs(60);

/// What is asked about forges: their CLIs and their API.
pub(crate) struct Forges {
    exec: RwLock<Exec>,
    http: RwLock<Arc<dyn Http>>,
    known: Mutex<HashMap<String, (Instant, Option<&'static Known>)>>,
    trust: Mutex<HashMap<String, (Instant, Trust)>>,
}

impl Forges {
    pub(crate) fn new(spawner: Spawner) -> Self {
        Forges {
            exec: RwLock::new(Exec::new(spawner)),
            http: RwLock::new(Arc::new(Net)),
            known: Mutex::default(),
            trust: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn use_fakes(&self, exec: Exec, http: Arc<dyn Http>) {
        *self.exec.write() = exec;
        *self.http.write() = http;
    }

    #[cfg(test)]
    pub(crate) fn forget(&self) {
        self.known.lock().clear();
    }

    fn http(&self) -> Arc<dyn Http> {
        self.http.read().clone()
    }

    fn exec(&self) -> Exec {
        self.exec.read().clone()
    }

    fn known(&self, host: &str) -> Option<&'static Known> {
        if let Some(known) = forge_hosts::by_host(host) {
            return Some(known);
        }
        remember(&self.known, host, || forge_hosts::find(&self.exec(), host))
    }

    fn trust(&self, host: &str, port: u16, keys: &[&str]) -> Trust {
        let id = format!("{host}:{port} {}", keys.join(" "));
        remember(&self.trust, &id, || {
            forge_hosts::trust(Some(&*self.http()), host, port, keys)
        })
    }

    /// The repository of `url` with the user's login of its forge; `None` without one.
    fn signed_in<'a>(&self, url: &'a RemoteUrl, held: &'a mut Login) -> Option<ForgeRepo<'a>> {
        let known = self.known(url.host())?;
        let forge = known.forge()?;
        let (owner, repo) = url.owner_repo()?;
        held.host = forge_hosts::web_host(url);
        held.token = (forge.token)(&self.exec(), &held.host)?;
        Some(ForgeRepo {
            forge,
            site: &known.site,
            host: &held.host,
            owner,
            repo,
            token: &held.token,
        })
    }
}

/// What a [`ForgeRepo`] borrows. No `Debug`.
#[derive(Default)]
struct Login {
    host: String,
    token: String,
}

fn remember<T: Copy>(
    of: &Mutex<HashMap<String, (Instant, T)>>,
    key: &str,
    ask: impl FnOnce() -> T,
) -> T {
    if let Some((at, answer)) = of.lock().get(key) {
        if at.elapsed() < REMEMBER {
            return *answer;
        }
    }
    let answer = ask();
    let mut all = of.lock();
    all.retain(|_, (at, _)| at.elapsed() < REMEMBER);
    all.insert(key.to_string(), (Instant::now(), answer));
    answer
}

fn forges_of<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<Arc<Forges>, AppError> {
    crate::features::state_of::<R, Forges>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

/// The repository to offer, in both ways to write it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GitDefaults {
    pub ssh: Option<String>,
    pub https: Option<String>,
    /// A deploy key is what to begin with.
    pub deploy_key: bool,
    pub token_hint: String,
    /// Who the vault here signs its versions as.
    pub name: Option<String>,
    pub email: Option<String>,
}

/// `url` as a server can have it, with its other form: the forge's own word for it when the user is
/// signed in there, else what is usual.
fn both_forms(forges: &Forges, url: &RemoteUrl) -> GitDefaults {
    let known = forges.known(url.host());
    let mut login = Login::default();
    let facts = forges
        .signed_in(url, &mut login)
        .and_then(|at| deploy_keys::look(&*forges.http(), &at).ok())
        .unwrap_or_default();
    let taken = |text: Option<String>| text.filter(|t| RemoteUrl::for_server(t).is_ok());
    let over_ssh = url.scheme == Scheme::Ssh;
    let guess = || {
        let web = forge_hosts::web_host(url);
        let over_web = url.as_https().replacen(url.host(), &web, 1);
        RemoteUrl::read(&over_web).map(|u| u.as_https())
    };
    GitDefaults {
        ssh: match over_ssh {
            true => Some(url.text().to_string()),
            false => taken(facts.ssh_url).or_else(|| Some(url.as_ssh())),
        },
        https: match over_ssh {
            true => taken(facts.clone_url).or_else(guess),
            false => Some(url.as_https()),
        },
        deploy_key: over_ssh || known.is_some(),
        token_hint: known
            .map_or(forge_hosts::TOKEN_HINT, Known::token_hint)
            .to_string(),
        name: None,
        email: None,
    }
}

fn empty_defaults() -> GitDefaults {
    GitDefaults {
        deploy_key: true,
        token_hint: forge_hosts::TOKEN_HINT.into(),
        ..Default::default()
    }
}

/// The remote of the vault at `root`, for its server.
fn vault_defaults(forges: &Forges, root: &Path) -> GitDefaults {
    let Ok(Some(repo)) = crate::git::Repo::open(root) else {
        return empty_defaults();
    };
    let url = crate::git::config_write::remote_url(root, REMOTE)
        .ok()
        .flatten();
    let url = url
        .and_then(|u| RemoteUrl::read(&u))
        .filter(|u| matches!(u.scheme, Scheme::Https | Scheme::Ssh));
    let mut out = url.map_or_else(empty_defaults, |u| both_forms(forges, &u));
    if let Ok(who) = repo.identities() {
        out.name = Some(who.author.name);
        out.email = Some(who.author.email);
    }
    out
}

/// The repository of the vault in this window, or `url` as it was typed.
#[tauri::command]
pub async fn server_git_defaults<R: Runtime>(
    url: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<GitDefaults, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        let forges = forges_of(&app)?;
        match url {
            Some(text) => {
                let url = RemoteUrl::for_server(&text).map_err(AppError::Refused)?;
                Ok(both_forms(&forges, &url))
            }
            None => {
                let window = app.state::<crate::state::AppState>().get(&label);
                let root = window.and_then(|w| w.workspace_root.read().clone());
                Ok(root.map_or_else(empty_defaults, |root| vault_defaults(&forges, &root)))
            }
        }
    })
    .await
}

/// What the host's keys are to this desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum HostKeyTrust {
    Published,
    Unknown,
    Mismatch,
}

impl From<Trust> for HostKeyTrust {
    fn from(t: Trust) -> Self {
        match t {
            Trust::Published => HostKeyTrust::Published,
            Trust::Unknown => HostKeyTrust::Unknown,
            Trust::Mismatch => HostKeyTrust::Mismatch,
        }
    }
}

/// A server's Git with what this desktop knows about its forge.
#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GitView {
    pub status: HostGitStatus,
    /// The forge's name, or its host.
    pub site: Option<String>,
    /// `owner/repo`.
    pub repo: Option<String>,
    pub keys_page: Option<String>,
    pub add_hint: String,
    pub host_key: Option<HostKeyTrust>,
    /// The same repository where port 22 is closed.
    pub other_port: Option<String>,
    /// There are deploy keys on the forge that this server does not use any more.
    pub old_keys: bool,
}

fn view_of(forges: &Forges, status: HostGitStatus, recorded: &[DeployKey]) -> GitView {
    let url = status.ssh.as_ref().and_then(|s| RemoteUrl::read(&s.url));
    let known = url.as_ref().and_then(|u| forges.known(u.host()));
    let host_key = status
        .ssh
        .as_ref()
        .filter(|s| !s.scanned.is_empty())
        .map(|s| {
            let keys: Vec<&str> = s.scanned.iter().map(|k| k.fingerprint.as_str()).collect();
            forges.trust(&s.host, s.port, &keys).into()
        });
    let of = |f: fn(&Known, &RemoteUrl) -> Option<String>| f(known?, url.as_ref()?);
    GitView {
        site: known
            .map(|k| k.site.clone())
            .or_else(|| url.as_ref().map(|u| u.host().to_string())),
        repo: url
            .as_ref()
            .and_then(|u| u.owner_repo())
            .map(|(owner, repo)| format!("{owner}/{repo}")),
        keys_page: of(forge_hosts::keys_page),
        add_hint: known
            .map_or(forge_hosts::ADD_HINT, Known::add_hint)
            .to_string(),
        host_key,
        other_port: url.as_ref().and_then(forge_hosts::other_port),
        old_keys: settled(&status) && recorded.iter().any(|k| !in_use(&status, k)),
        status,
    }
}

/// The server works with what it was told last: a key before it is of no use.
fn settled(s: &HostGitStatus) -> bool {
    let quiet = !s.syncing && !s.cloning && s.error.is_none();
    quiet && (s.auth == Some(GitAuth::Token) || s.ssh.as_ref().is_some_and(|ssh| ssh.verified))
}

fn keys(s: &HostGitStatus) -> impl Iterator<Item = &HostGitKey> {
    let ssh = s.ssh.as_ref();
    ssh.into_iter()
        .flat_map(|ssh| ssh.next_key.iter().chain(&ssh.key))
}

fn in_use(s: &HostGitStatus, key: &DeployKey) -> bool {
    keys(s).any(|k| k.public.trim() == key.public)
}

/// Whose key it is to add: the one that waits, else the one in use. A mounted one is the user's.
fn made_key(s: &HostGitStatus) -> Option<&HostGitKey> {
    keys(s).find(|k| k.source == GitKeySource::Made)
}

/// A server and the forges, for one command.
struct Setup<'a, R: Runtime> {
    app: &'a tauri::AppHandle<R>,
    target: Target,
    host: HostRecord,
    forges: Arc<Forges>,
}

impl<'a, R: Runtime> Setup<'a, R> {
    fn of(app: &'a tauri::AppHandle<R>, id: &str) -> Result<Self, AppError> {
        Ok(Setup {
            app,
            target: Target::of(app, id)?,
            host: stored_host(&app_data(app)?, id)?,
            forges: forges_of(app)?,
        })
    }

    fn call(&self, cmd: &str) -> Result<HostGitStatus, AppError> {
        self.target.call(SHORT, cmd, None::<&()>)
    }

    fn status(&self) -> Result<HostGitStatus, AppError> {
        self.call("git.status")
    }

    fn view(&self, status: HostGitStatus) -> Result<GitView, AppError> {
        let recorded = store::deploy_keys(&app_data(self.app)?, &self.host.host_id);
        Ok(view_of(&self.forges, status, &recorded.map_err(io_err)?))
    }
}

/// What a server's Git is and does now.
#[tauri::command]
pub async fn server_git_view<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<GitView, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        s.view(s.status()?)
    })
    .await
}

/// The key and the host's keys for the repository at `url`: the server begins, and the view says
/// how far it is.
#[tauri::command]
pub async fn server_git_prepare<R: Runtime>(
    id: String,
    url: String,
    key: GitKeySource,
    new_key: bool,
    app: tauri::AppHandle<R>,
) -> Result<GitView, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let args = GitSshPrepareArgs { url, key, new_key };
        s.view(s.target.call(SHORT, "git.ssh.prepare", Some(&args))?)
    })
    .await
}

/// What the page sends to link a server to a repository. The token is not here: the user typed it in
/// the window for secrets, which sent it.
#[derive(Debug, Clone, Default, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitSetup {
    /// Absent: the one it has.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub auth: Option<GitAuth>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    /// The fingerprints the user was shown and accepted.
    #[serde(default)]
    pub host_keys: Vec<String>,
}

/// Checks the access and syncs. `None`: the user did not trust the host's key, or is being asked.
#[tauri::command]
pub async fn server_git_setup<R: Runtime>(
    id: String,
    setup: GitSetup,
    app: tauri::AppHandle<R>,
) -> Result<Option<GitView>, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        if !setup.host_keys.is_empty() && !trusted(&s, &setup.host_keys)? {
            return Ok(None);
        }
        let args = GitSetupArgs {
            token_for_url: setup.auth == Some(GitAuth::Token),
            url: setup.url,
            name: setup.name,
            email: setup.email,
            // a server from before SSH does not know the word, and a token is all it has
            auth: setup.auth.filter(|a| *a != GitAuth::Token),
            host_keys: setup.host_keys,
        };
        let status = s.target.call(SHORT, "git.setup", Some(&args))?;
        s.view(status).map(Some)
    })
    .await
}

/// A key that its forge does not publish is accepted in the native dialog, which no page answers.
fn trusted<R: Runtime>(s: &Setup<'_, R>, accepted: &[String]) -> Result<bool, AppError> {
    let status = s.status()?;
    let Some(ssh) = &status.ssh else {
        return Ok(true);
    };
    let keys: Vec<&str> = accepted.iter().map(String::as_str).collect();
    if s.forges.trust(&ssh.host, ssh.port, &keys) != Trust::Mismatch {
        return Ok(true);
    }
    let site = s.forges.known(&ssh.host).map_or(&ssh.host, |k| &k.site);
    ask(s, questions::trust_host_key(site, &ssh.host, &accepted[0])).map(|a| a == Some(true))
}

/// The user's answer about the server; `None` when another question about it is open.
fn ask<R: Runtime>(s: &Setup<'_, R>, question: Question) -> Result<Option<bool>, AppError> {
    let Some(held) = question_about(s.app, &s.host)? else {
        return Ok(None);
    };
    ask_user(s.app, &held, question, &StopSignal::default()).map(Some)
}

#[tauri::command]
pub async fn server_git_sync<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<GitView, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        s.view(s.call("git.sync")?)
    })
    .await
}

/// Whether "Add it for me" has something to add with: a login on this computer that administers the
/// repository.
#[tauri::command]
pub async fn server_git_can_add<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let status = s.status()?;
        let url = status
            .ssh
            .as_ref()
            .and_then(|ssh| RemoteUrl::read(&ssh.url));
        let (Some(_), Some(url)) = (made_key(&status), url) else {
            return Ok(false);
        };
        let mut login = Login::default();
        let at = s.forges.signed_in(&url, &mut login);
        let facts = at.map(|at| deploy_keys::look(&*s.forges.http(), &at));
        Ok(facts.is_some_and(|f| f.is_ok_and(|f| f.admin)))
    })
    .await
}

/// How adding the key ended: nothing said is done.
#[derive(Debug, Clone, Default, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct KeyAdded {
    /// Why it was not added.
    pub line: Option<String>,
    pub next: Option<KeyNext>,
}

/// What to do instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum KeyNext {
    Token,
    NewKey,
}

/// Adds the server's key on the forge, with the user's own login there.
#[tauri::command]
pub async fn server_git_key_add<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<KeyAdded, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let status = s.status()?;
        let no = |line: &str| AppError::Refused(line.into());
        let key = made_key(&status).ok_or_else(|| no("There is no deploy key yet"))?;
        let ssh = status.ssh.as_ref();
        let url = ssh.and_then(|ssh| RemoteUrl::read(&ssh.url));
        let url = url.ok_or_else(|| no("There is no deploy key yet"))?;
        let mut login = Login::default();
        let at = s.forges.signed_in(&url, &mut login);
        let at = at.ok_or_else(|| no("You are not signed in there on this computer"))?;
        let title = format!("Writer: {}", s.host.name);
        let public = key.public.trim();
        // on record before it is on the forge: a quit between the two leaves none unknown
        let made = DeployKey {
            site: at.site.to_string(),
            host: at.host.to_string(),
            owner: at.owner.to_string(),
            repo: at.repo.to_string(),
            public: public.to_string(),
            title: Some(title.clone()),
        };
        let data = app_data(&app)?;
        store::keep_deploy_key(&data, &s.host.host_id, made).map_err(io_err)?;
        let Err(e) = deploy_keys::add(&*s.forges.http(), &at, &title, public) else {
            return Ok(KeyAdded::default());
        };
        // an answer that got lost may have been a yes
        if !matches!(e, KeyError::Other(_)) {
            store::forget_deploy_key(&data, &s.host.host_id, public).map_err(io_err)?;
        }
        Ok(KeyAdded {
            line: Some(at.line(&e)),
            next: match e {
                KeyError::Disallowed => Some(KeyNext::Token),
                KeyError::UsedElsewhere => Some(KeyNext::NewKey),
                _ => None,
            },
        })
    })
    .await
}

/// A deploy key the user has to delete on the forge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct KeyLeft {
    pub line: String,
    pub page: Option<String>,
}

/// Takes `keys` off their forges: those Writer added, with the user's login. What it could not take
/// away, or the user added, is said.
pub(super) fn take_away<R: Runtime>(app: &tauri::AppHandle<R>, keys: &[DeployKey]) -> Vec<KeyLeft> {
    let Ok(forges) = forges_of(app) else {
        return keys.iter().map(|k| left(None, k)).collect();
    };
    let gone = |key: &DeployKey, url: &RemoteUrl| {
        let mut login = Login::default();
        let at = forges.signed_in(url, &mut login);
        key.title.is_some()
            && at.is_some_and(|at| deploy_keys::remove(&*forges.http(), &at, &key.public).is_ok())
    };
    let mut out = Vec::new();
    for key in keys {
        let url = RemoteUrl::read(&format!("https://{}/{}/{}", key.host, key.owner, key.repo));
        match url {
            Some(url) if gone(key, &url) => {}
            Some(url) => {
                let known = forges.known(&key.host);
                out.push(left(
                    known.and_then(|k| forge_hosts::keys_page(k, &url)),
                    key,
                ));
            }
            None => out.push(left(None, key)),
        }
    }
    out
}

fn left(page: Option<String>, key: &DeployKey) -> KeyLeft {
    let named = key
        .title
        .as_ref()
        .map_or_else(String::new, |t| format!(" \u{201c}{t}\u{201d}"));
    KeyLeft {
        line: format!("Delete the deploy key{named} on {}", key.site),
        page,
    }
}

/// Once the server works with a new key, or without one: those it had are taken off the forge. The
/// key the user added by hand is kept on record, so that they are told of it when it is of no use.
#[tauri::command]
pub async fn server_git_tidy<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<Vec<KeyLeft>, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let (data, host_id) = (app_data(&app)?, &s.host.host_id);
        let status = s.status()?;
        if !settled(&status) {
            return Ok(Vec::new());
        }
        let recorded = store::deploy_keys(&data, host_id).map_err(io_err)?;
        let url = status
            .ssh
            .as_ref()
            .and_then(|ssh| RemoteUrl::read(&ssh.url));
        if let (Some(key), Some(url)) = (made_key(&status), &url) {
            let is_new = !recorded.iter().any(|k| k.public == key.public.trim());
            if let (true, Some((owner, repo))) = (is_new, url.owner_repo()) {
                let known = s.forges.known(url.host());
                let by_hand = DeployKey {
                    site: known.map_or(url.host(), |k| &k.site).to_string(),
                    host: forge_hosts::web_host(url),
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                    public: key.public.trim().to_string(),
                    title: None,
                };
                store::keep_deploy_key(&data, host_id, by_hand).map_err(io_err)?;
            }
        }
        let old: Vec<DeployKey> = recorded
            .into_iter()
            .filter(|k| !in_use(&status, k))
            .collect();
        let said = take_away(&app, &old);
        for key in &old {
            store::forget_deploy_key(&data, host_id, &key.public).map_err(io_err)?;
        }
        Ok(said)
    })
    .await
}

/// How removing the remote ended.
#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRemoved {
    pub view: GitView,
    pub keys_left: Vec<KeyLeft>,
}

/// Unlinks the server's vault, on the user's yes. `None`: they said no, or are being asked.
#[tauri::command]
pub async fn server_git_remove<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<Option<RemoteRemoved>, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let (data, host_id) = (app_data(&app)?, &s.host.host_id);
        connections_of(&app)?.check_free(&super::commands::operation_keys(&s.host))?;
        let recorded = || store::deploy_keys(&data, host_id).map_err(io_err);
        let remote = s.status()?.remote;
        let question = questions::remove_remote(&s.host, remote.as_deref()).with_keys(&recorded()?);
        if ask(&s, question)? != Some(true) {
            return Ok(None);
        }
        let status = s.call("git.remote.remove")?;
        let old = recorded()?;
        let keys_left = take_away(&app, &old);
        for key in &old {
            store::forget_deploy_key(&data, host_id, &key.public).map_err(io_err)?;
        }
        let view = s.view(status)?;
        Ok(Some(RemoteRemoved { view, keys_left }))
    })
    .await
}
