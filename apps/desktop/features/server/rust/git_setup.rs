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
    GitAuth, GitKeySource, GitSetupArgs, GitSshPrepareArgs, HostGitKey, HostGitKind, HostGitStatus,
};
use crate::error::AppError;
use crate::features::scope::Spawner;

use crate::git::deploy_keys::{self, ForgeRepo, Http, KeyError, Owner, Reply, Request};
use crate::git::forge_hosts::{self, Known, Trust};
use crate::git::remote_url::{RemoteUrl, Scheme};
use crate::git::transport::{Exec, REMOTE};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{Manager, Runtime};

/// How long an answer about a host is good for: a page asks each second while the server works, and
/// finding a forge starts `fj` and `gh`.
const REMEMBER: Duration = Duration::from_secs(60);

/// The network ([`deploy_keys::send`]), on the app's runtime.
struct Net;

impl Http for Net {
    fn send(&self, request: &Request<'_>) -> Result<Reply, String> {
        tauri::async_runtime::block_on(deploy_keys::send(request))
    }
}

/// What is asked about forges: their CLIs and their API.
pub(crate) struct Forges {
    exec: RwLock<Exec>,
    http: RwLock<Arc<dyn Http>>,
    known: Mutex<HashMap<String, (Instant, Option<&'static Known>)>>,
    trust: Mutex<HashMap<String, (Instant, Trust)>>,
    /// The repository the user chose here for a server, by its host id. What a server says it was
    /// told is not it.
    chosen: Mutex<HashMap<String, String>>,
}

impl Forges {
    pub(crate) fn new(spawner: Spawner) -> Self {
        Forges {
            exec: RwLock::new(Exec::new(spawner)),
            http: RwLock::new(Arc::new(Net)),
            known: Mutex::default(),
            trust: Mutex::default(),
            chosen: Mutex::default(),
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
        self.chosen.lock().clear();
    }

    fn http(&self) -> Arc<dyn Http> {
        self.http.read().clone()
    }

    fn exec(&self) -> Exec {
        self.exec.read().clone()
    }

    /// The forge of `url`. One of the user's own is listed by their CLI with the port of its web.
    fn known(&self, url: &RemoteUrl) -> Option<&'static Known> {
        forge_hosts::by_host(url.host()).or_else(|| {
            let host = forge_hosts::web_host(url);
            remember(&self.known, &host, || {
                forge_hosts::find(&self.exec(), &host)
            })
        })
    }

    fn trust(&self, url: &RemoteUrl, keys: &[&str]) -> Trust {
        let (host, port) = (url.host(), url.ssh_port());
        let id = format!("{host}:{port} {}", keys.join(" "));
        remember(&self.trust, &id, || {
            forge_hosts::trust(Some(&*self.http()), host, port, keys)
        })
    }

    /// The repository of `url` with the user's login of its forge; `None` without one.
    fn signed_in<'a>(&self, url: &'a RemoteUrl, held: &'a mut Login) -> Option<ForgeRepo<'a>> {
        let known = self.known(url)?;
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

fn remember<T: Clone>(
    of: &Mutex<HashMap<String, (Instant, T)>>,
    key: &str,
    ask: impl FnOnce() -> T,
) -> T {
    if let Some((at, answer)) = of.lock().get(key) {
        if at.elapsed() < REMEMBER {
            return answer.clone();
        }
    }
    let answer = ask();
    let mut all = of.lock();
    all.retain(|_, (at, _)| at.elapsed() < REMEMBER);
    all.insert(key.to_string(), (Instant::now(), answer.clone()));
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
    let known = forges.known(url);
    let mut login = Login::default();
    let facts = forges
        .signed_in(url, &mut login)
        .and_then(|at| deploy_keys::look(&*forges.http(), &at).ok())
        .unwrap_or_default();
    let taken = |text: Option<String>| text.filter(|t| RemoteUrl::for_server(t).is_ok());
    let over_ssh = url.scheme == Scheme::Ssh;
    let guess = || Some(url.https_at(&forge_hosts::web_host(url)));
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

/// What to offer for a server: the remote of the vault at `root`, and who signs here.
fn own_defaults(forges: &Forges, root: Option<&Path>) -> GitDefaults {
    let opened = root.and_then(|root| Some((root, crate::git::Repo::open(root).ok()??)));
    let mut out = opened
        .as_ref()
        .map_or_else(empty_defaults, |(root, _)| remote_defaults(forges, root));
    let who = match &opened {
        Some((_, repo)) => repo.identities().ok().map(|who| who.author),
        None => crate::git::repo::global_identity(),
    };
    if let Some(who) = who {
        out.name = Some(who.name);
        out.email = Some(who.email);
    }
    out
}

fn remote_defaults(forges: &Forges, root: &Path) -> GitDefaults {
    let url = crate::git::config_write::remote_url(root, REMOTE)
        .ok()
        .flatten();
    let url = url
        .and_then(|u| RemoteUrl::read(&u))
        .filter(|u| matches!(u.scheme, Scheme::Https | Scheme::Ssh));
    url.map_or_else(empty_defaults, |u| both_forms(forges, &u))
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
                Ok(own_defaults(&forges, root.as_deref()))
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

impl HostKeyTrust {
    /// And the keys that its forge does not publish.
    fn of(t: Trust) -> (Self, Vec<String>) {
        match t {
            Trust::Published => (HostKeyTrust::Published, Vec::new()),
            Trust::Unknown => (HostKeyTrust::Unknown, Vec::new()),
            Trust::Mismatch(strangers) => (HostKeyTrust::Mismatch, strangers),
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
    /// Which of the scanned keys the forge does not publish, for `Mismatch`.
    pub unpublished: Vec<String>,
    /// The same repository where port 22 is closed.
    pub other_port: Option<String>,
    /// There are deploy keys on the forge that this server does not use any more.
    pub old_keys: bool,
}

fn view_of(forges: &Forges, status: HostGitStatus, recorded: &[DeployKey]) -> GitView {
    let url = status.ssh.as_ref().and_then(|s| RemoteUrl::read(&s.url));
    let known = url.as_ref().and_then(|u| forges.known(u));
    let scanned = status.ssh.as_ref().filter(|s| !s.scanned.is_empty());
    let (host_key, unpublished) = match (scanned, &url) {
        (Some(s), Some(url)) => {
            let keys: Vec<&str> = s.scanned.iter().map(|k| k.fingerprint.as_str()).collect();
            let (trust, strangers) = HostKeyTrust::of(forges.trust(url, &keys));
            (Some(trust), strangers)
        }
        _ => (None, Vec::new()),
    };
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
        unpublished,
        other_port: url.as_ref().and_then(forge_hosts::other_port),
        old_keys: settled(&status) && recorded.iter().any(|k| !in_use(&status, k)),
        status,
    }
}

/// The server works with what it was told last, or was told to sync no more: a key before it is of no
/// use.
fn settled(s: &HostGitStatus) -> bool {
    let quiet = !s.syncing && !s.cloning && s.error.is_none();
    let alone = s.kind == HostGitKind::Private && s.remote.is_none() && s.ssh.is_none();
    let verified = s.ssh.as_ref().is_some_and(|ssh| ssh.verified);
    quiet && (alone || verified || (s.auth == Some(GitAuth::Token) && s.ssh.is_none()))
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

    /// The user chose the repository at `url` for this server.
    fn choose(&self, url: String) {
        let mut chosen = self.forges.chosen.lock();
        chosen.insert(self.host.host_id.clone(), url);
    }

    /// `status` as the page shows it. A key of the server's that is not on record gets there now,
    /// before the user can copy it: one they add by hand, and then give up, is one to tell them of.
    fn view(&self, status: HostGitStatus) -> Result<GitView, AppError> {
        let mut recorded = self.recorded()?;
        // (the address is the one of the key that is shown, and can be another one than the key in
        // use has)
        let shown = keys(&status).next();
        let shown = shown.filter(|k| k.source == GitKeySource::Made);
        let new = shown.filter(|key| !recorded.iter().any(|k| k.public == key.public.trim()));
        if let Some(key) = new.and_then(|key| self.by_hand(&status, key)) {
            let data = app_data(self.app)?;
            store::keep_deploy_key(&data, &self.host.host_id, key.clone()).map_err(io_err)?;
            recorded.push(key);
        }
        Ok(view_of(&self.forges, status, &recorded))
    }

    fn recorded(&self) -> Result<Vec<DeployKey>, AppError> {
        store::deploy_keys(&app_data(self.app)?, &self.host.host_id).map_err(io_err)
    }

    /// The record of `key` for the repository of `status`, as one the user adds themselves.
    fn by_hand(&self, status: &HostGitStatus, key: &HostGitKey) -> Option<DeployKey> {
        let url = RemoteUrl::read(&status.ssh.as_ref()?.url)?;
        let (owner, repo) = url.owner_repo()?;
        let known = self.forges.known(&url);
        Some(DeployKey {
            site: known.map_or(url.host(), |k| &k.site).to_string(),
            host: forge_hosts::web_host(&url),
            owner: owner.to_string(),
            repo: repo.to_string(),
            public: key.public.trim().to_string(),
            title: None,
        })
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
/// how far it is. `chosen`: the user confirmed this address in the form, so a key may be added there;
/// an address the page only has from the server is none they chose.
#[tauri::command]
pub async fn server_git_prepare<R: Runtime>(
    id: String,
    url: String,
    key: GitKeySource,
    new_key: bool,
    chosen: bool,
    app: tauri::AppHandle<R>,
) -> Result<GitView, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        // (as the server keeps it)
        let kept = RemoteUrl::for_server(&url).map(|u| u.text().to_string());
        let args = GitSshPrepareArgs { url, key, new_key };
        let status = s.target.call(SHORT, "git.ssh.prepare", Some(&args))?;
        if let (true, Ok(kept)) = (chosen, kept) {
            s.choose(kept);
        }
        s.view(status)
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
    /// Nobody clicked: nothing may be asked about.
    #[serde(default)]
    pub by_itself: bool,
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
        if !setup.host_keys.is_empty() && !trusted(&s, &setup)? {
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

/// Keys that their forge does not publish are accepted in the native dialog, which names each of them
/// and which no page answers; once, for as long as the host shows no other.
fn trusted<R: Runtime>(s: &Setup<'_, R>, setup: &GitSetup) -> Result<bool, AppError> {
    let status = s.status()?;
    let ssh = status.ssh.as_ref();
    let Some((ssh, url)) = ssh.and_then(|ssh| Some((ssh, RemoteUrl::read(&ssh.url)?))) else {
        return Ok(true);
    };
    let accepted: Vec<&str> = setup.host_keys.iter().map(String::as_str).collect();
    let shown: BTreeSet<&str> = accepted.iter().copied().collect();
    let scanned = ssh.scanned.iter().map(|k| k.fingerprint.as_str());
    if ssh.host_key_accepted && shown == scanned.collect() {
        return Ok(true);
    }
    let Trust::Mismatch(strangers) = s.forges.trust(&url, &accepted) else {
        return Ok(true);
    };
    if setup.by_itself {
        return Ok(false);
    }
    let named = |print: &String| {
        let key = ssh.scanned.iter().find(|k| k.fingerprint == *print);
        key.map_or_else(|| print.clone(), |k| format!("{} {print}", k.algorithm))
    };
    let strangers: Vec<String> = strangers.iter().map(named).collect();
    let site = s.forges.known(&url).map_or(url.host(), |k| &k.site);
    ask(s, questions::trust_host_key(site, url.host(), &strangers)).map(|a| a == Some(true))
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

/// Does the server still have the key `public` for the repository at `url`? What the user was shown is
/// what is added: a server (or another computer that set it up meanwhile) cannot put another key or
/// another repository in its place.
fn still_shown<R: Runtime>(s: &Setup<'_, R>, url: &str, public: &str) -> Result<(), AppError> {
    let status = s.status()?;
    let key = made_key(&status).is_some_and(|k| k.public.trim() == public);
    if key && status.ssh.as_ref().is_some_and(|ssh| ssh.url == url) {
        return Ok(());
    }
    let line = "The server has another key or repository now. Look at it again.";
    Err(AppError::Refused(line.into()))
}

/// Adds the server's key `public_key` to the repository at `url` on the forge, with the user's own login
/// there. Both are what the page showed. A repository the user did not choose here is asked about.
/// `None`: they said no, or are being asked.
#[tauri::command]
pub async fn server_git_key_add<R: Runtime>(
    id: String,
    url: String,
    public_key: String,
    app: tauri::AppHandle<R>,
) -> Result<Option<KeyAdded>, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let public = public_key.trim();
        let no = |line: &str| AppError::Refused(line.into());
        still_shown(&s, &url, public)?;
        let chosen = s.forges.chosen.lock().get(&s.host.host_id).cloned();
        if chosen.as_ref().is_some_and(|c| *c != url) {
            let line = "This is not the repository you chose here. Click Change to choose it.";
            return Err(no(line));
        }
        let at = RemoteUrl::for_server(&url).map_err(AppError::Refused)?;
        let mut login = Login::default();
        let at = s.forges.signed_in(&at, &mut login);
        let at = at.ok_or_else(|| no("You are not signed in there on this computer"))?;
        if chosen.is_none() {
            let question =
                questions::add_key(&s.host, &format!("{}/{}", at.owner, at.repo), at.site);
            if ask(&s, question)? != Some(true) {
                return Ok(None);
            }
            still_shown(&s, &url, public)?;
            s.choose(url.clone());
        }
        let (data, host_id) = (app_data(&app)?, &s.host.host_id);
        let keep = |key| store::keep_deploy_key(&data, host_id, key).map_err(io_err);
        let recorded = store::deploy_keys(&data, host_id).map_err(io_err)?;
        let before = recorded.into_iter().find(|k| k.public == public);
        let ours = before.as_ref().and_then(|k| k.title.clone());
        let title = ours
            .clone()
            .unwrap_or_else(|| deploy_keys::title(&s.host.name, public));
        let record = |title: Option<&str>| DeployKey {
            site: at.site.to_string(),
            host: at.host.to_string(),
            owner: at.owner.to_string(),
            repo: at.repo.to_string(),
            public: public.to_string(),
            title: title.map(String::from),
        };
        if ours.is_none() {
            // on record before it is on the forge: a quit between the two leaves none unknown
            keep(record(Some(&title)))?;
        }
        let e = match deploy_keys::add(&*s.forges.http(), &at, &title, public) {
            Ok(Owner::Writer) => return Ok(Some(KeyAdded::default())),
            Ok(Owner::User) => {
                keep(record(None))?;
                return Ok(Some(KeyAdded::default()));
            }
            Err(e) => e,
        };
        match &e {
            // an answer that got lost may have been a yes
            KeyError::Other(_) => {}
            KeyError::ReadOnly => keep(record(None))?,
            // a refusal says nothing of a key that was added before
            _ if ours.is_some() => {}
            _ => match before {
                Some(before) => keep(before)?,
                None => store::forget_deploy_key(&data, host_id, public).map_err(io_err)?,
            },
        }
        Ok(Some(KeyAdded {
            line: Some(at.line(&e)),
            next: match e {
                KeyError::Disallowed => Some(KeyNext::Token),
                KeyError::UsedElsewhere | KeyError::ReadOnly => Some(KeyNext::NewKey),
                _ => None,
            },
        }))
    })
    .await
}

/// A deploy key the user has to delete on the forge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct KeyLeft {
    pub line: String,
    pub page: Option<String>,
    pub public: String,
}

/// Takes `keys` off their forges: those Writer added, with the user's login. What it could not take
/// away, or the user may have added and is not seen to be gone, is said.
fn take_away<R: Runtime>(app: &tauri::AppHandle<R>, keys: &[DeployKey]) -> Vec<KeyLeft> {
    let Ok(forges) = forges_of(app) else {
        return keys.iter().map(|k| left(None, k)).collect();
    };
    let gone = |key: &DeployKey, url: &RemoteUrl| {
        let mut login = Login::default();
        let Some(at) = forges.signed_in(url, &mut login) else {
            return false;
        };
        let (http, public) = (forges.http(), &key.public);
        match &key.title {
            Some(title) => deploy_keys::remove(&*http, &at, title, public) == Ok(Owner::Writer),
            None => deploy_keys::is_there(&*http, &at, public) == Ok(false),
        }
    };
    let mut out = Vec::new();
    for key in keys {
        let url = RemoteUrl::read(&format!("https://{}/{}/{}", key.host, key.owner, key.repo));
        match url {
            Some(url) if gone(key, &url) => {}
            Some(url) => {
                let known = forges.known(&url);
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
    let site = &key.site;
    KeyLeft {
        line: match &key.title {
            Some(t) => format!("Delete the deploy key \u{201c}{t}\u{201d} on {site}"),
            // shown to the user: whether they added it is not known
            None => format!("If you added the server's deploy key on {site}, delete it"),
        },
        page,
        public: key.public.clone(),
    }
}

/// Takes `keys` of the host `host_id` off their forges and then off the record. What is left stays on
/// record, so that it is tried again and the user is told of it until they dismiss it.
pub(super) fn retire<R: Runtime>(
    app: &tauri::AppHandle<R>,
    data: &Path,
    host_id: &str,
    keys: &[DeployKey],
) -> Vec<KeyLeft> {
    let left = take_away(app, keys);
    for key in keys {
        if left.iter().any(|l| l.public == key.public) {
            continue;
        }
        if let Err(e) = store::forget_deploy_key(data, host_id, &key.public) {
            // (it is off the forge: the next try finds that, and forgets it)
            log::warn!(target: "server", "a deploy key was not taken off the record: {e}");
        }
    }
    left
}

/// The keys that servers which are not here any more left on a forge: each is tried again, and those
/// the user has to delete are said. `dismissed`: as for [`server_git_tidy`].
#[tauri::command]
pub async fn server_git_keys_left<R: Runtime>(
    dismissed: Vec<String>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<KeyLeft>, AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let mut left = Vec::new();
        for (host_id, keys) in store::orphan_keys(&data).map_err(io_err)? {
            let (told, keys): (Vec<_>, Vec<_>) = keys
                .into_iter()
                .partition(|k| dismissed.contains(&k.public));
            for key in told {
                store::forget_deploy_key(&data, &host_id, &key.public).map_err(io_err)?;
            }
            left.extend(retire(&app, &data, &host_id, &keys));
        }
        Ok(left)
    })
    .await
}

/// Once the server works with a new key, or without one: those it had are taken off the forge.
/// `dismissed`: the public halves of those they were told of and need to hear no more about.
#[tauri::command]
pub async fn server_git_tidy<R: Runtime>(
    id: String,
    dismissed: Vec<String>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<KeyLeft>, AppError> {
    blocking(move || {
        let s = Setup::of(&app, &id)?;
        let (data, host_id) = (app_data(&app)?, &s.host.host_id);
        // read before the server is asked: a key that is made and recorded meanwhile is not an old one
        let recorded = s.recorded()?;
        let status = s.status()?;
        let mut old: Vec<DeployKey> = recorded
            .into_iter()
            .filter(|k| !in_use(&status, k))
            .collect();
        for key in old.extract_if(.., |k| dismissed.contains(&k.public)) {
            store::forget_deploy_key(&data, host_id, &key.public).map_err(io_err)?;
        }
        if !settled(&status) {
            return Ok(Vec::new());
        }
        Ok(retire(&app, &data, host_id, &old))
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
        let now = || {
            let status = s.status()?;
            Ok::<_, AppError>((status.remote, status.ssh.map(|ssh| ssh.url)))
        };
        let asked = now()?;
        let question =
            questions::remove_remote(&s.host, asked.0.as_deref()).with_keys(&s.recorded()?);
        if ask(&s, question)? != Some(true) {
            return Ok(None);
        }
        // those the server has until now: one that another window adds after it is not to go
        let keys = s.recorded()?;
        // the yes was about the one that was named
        if now()? != asked {
            let line = "The server has another remote now. Look at it again.";
            return Err(AppError::Refused(line.into()));
        }
        let status = s.call("git.remote.remove")?;
        s.forges.chosen.lock().remove(host_id);
        let keys_left = retire(&app, &data, host_id, &keys);
        let view = s.view(status)?;
        Ok(Some(RemoteRemoved { view, keys_left }))
    })
    .await
}
