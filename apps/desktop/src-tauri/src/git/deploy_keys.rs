//! A repository's deploy keys on its forge, with the login the user already has in `gh` or `fj`: the
//! desktop adds the public half of a server's key, and takes away what it added. GitHub and Forgejo
//! have the same paths and bodies, so there is one client; what differs is [`Forge::api`]
//! (ADR 2026-12-30, "sync a server's vault over SSH", decision 6). The login is read at the moment
//! of use, goes to that one forge, and never to the server.

use super::forge::Forge;
use serde_json::{json, Value};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 1 << 20;
/// How many pages of keys are read. A forge gives 30 to 100 on one.
const MAX_PAGES: u32 = 10;
const TOO_MANY: &str = "it has too many deploy keys to look through";

/// One bounded request to a forge, so that tests give one of their own.
pub trait Http: Send + Sync {
    /// The forge's answer whatever its status; `Err` when there was none (one line).
    fn send(&self, request: &Request<'_>) -> Result<Reply, String>;
}

pub struct Request<'a> {
    pub method: &'static str,
    pub url: String,
    pub token: Option<&'a str>,
    pub body: Option<Value>,
}

impl Request<'_> {
    pub fn get(url: String) -> Request<'static> {
        Request {
            method: "GET",
            url,
            token: None,
            body: None,
        }
    }
}

pub struct Reply {
    pub status: u16,
    /// `Null` for a body that is no JSON.
    pub body: Value,
}

/// The request over the network, for the [`Http`] of whoever has a runtime to wait for it on. No
/// redirect is followed: it would carry the login somewhere else.
pub async fn send(request: &Request<'_>) -> Result<Reply, String> {
    if !request.url.starts_with("https:") {
        return Err("not an https address".into());
    }
    crate::tls::install_default_provider();
    // an error's own text can hold the URL: only what kind it is, is said
    let failed = |e: reqwest::Error| match e.is_timeout() {
        true => "no answer in time".to_string(),
        false => "it could not be reached".to_string(),
    };
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .user_agent(format!("writer/{}", crate::version::build_version()))
        .build()
        .map_err(failed)?;
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|_| "not a method".to_string())?;
    let mut call = client
        .request(method, &request.url)
        .header("Accept", "application/json");
    if let Some(token) = request.token {
        // both forges take this form
        call = call.header("Authorization", format!("token {token}"));
    }
    if let Some(body) = &request.body {
        call = call.json(body);
    }
    let mut answer = call.send().await.map_err(failed)?;
    let status = answer.status().as_u16();
    let mut bytes = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(failed)? {
        bytes.extend_from_slice(&part);
        if bytes.len() > MAX_BODY {
            return Err("its answer is too large".into());
        }
    }
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Reply { status, body })
}

/// A repository on a forge, and the login that opens it.
pub struct ForgeRepo<'a> {
    pub forge: &'static Forge,
    /// The forge's name as it is shown.
    pub site: &'a str,
    pub host: &'a str,
    pub owner: &'a str,
    pub repo: &'a str,
    pub token: &'a str,
}

/// What the forge says of a repository to who is signed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoFacts {
    pub ssh_url: Option<String>,
    pub clone_url: Option<String>,
    /// They may add a deploy key.
    pub admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// Not found counts too: a forge does not say which it is.
    NotAdmin,
    /// The organization allows no deploy keys.
    Disallowed,
    /// The key opens another repository.
    UsedElsewhere,
    /// Somebody added it here without write access. It is theirs, so it stays.
    ReadOnly,
    SignIn,
    /// Anything else, with the forge's own words.
    Other(String),
}

impl ForgeRepo<'_> {
    fn url(&self, rest: &str) -> String {
        let api = (self.forge.api)(self.host);
        format!("{api}/repos/{}/{}{rest}", self.owner, self.repo)
    }

    fn call(
        &self,
        http: &dyn Http,
        method: &'static str,
        rest: &str,
        body: Option<Value>,
    ) -> Result<Reply, KeyError> {
        let request = Request {
            method,
            url: self.url(rest),
            token: Some(self.token),
            body,
        };
        let reply = http.send(&request).map_err(KeyError::Other)?;
        match reply.status {
            401 => Err(KeyError::SignIn),
            403 | 404 => Err(KeyError::NotAdmin),
            _ => Ok(reply),
        }
    }

    /// The line for `e`.
    pub fn line(&self, e: &KeyError) -> String {
        match e {
            KeyError::NotAdmin => format!(
                "Only an admin of {}/{} can add a deploy key",
                self.owner, self.repo
            ),
            KeyError::Disallowed => {
                "This organization does not allow deploy keys. Use a token.".into()
            }
            KeyError::UsedElsewhere => "This key is used on another repository".into(),
            KeyError::ReadOnly => format!(
                "This key is on {}/{} without write access",
                self.owner, self.repo
            ),
            KeyError::SignIn => format!("Sign in again: {}", self.forge.login),
            KeyError::Other(why) if why.is_empty() => {
                format!("{} did not add the key", self.site)
            }
            KeyError::Other(why) => format!("{} did not add the key: {why}", self.site),
        }
    }
}

pub fn look(http: &dyn Http, at: &ForgeRepo<'_>) -> Result<RepoFacts, KeyError> {
    let reply = at.call(http, "GET", "", None)?;
    if reply.status != 200 {
        return Err(refusal(&reply));
    }
    let text = |key: &str| reply.body[key].as_str().map(String::from);
    Ok(RepoFacts {
        ssh_url: text("ssh_url"),
        clone_url: text("clone_url"),
        admin: reply.body["permissions"]["admin"] == true,
    })
}

struct Listed {
    id: u64,
    read_only: bool,
    title: String,
}

/// The key `public` as the forge has it here.
fn listed(http: &dyn Http, at: &ForgeRepo<'_>, public: &str) -> Result<Option<Listed>, KeyError> {
    for page in 1..=MAX_PAGES {
        let reply = at.call(http, "GET", &format!("/keys?page={page}"), None)?;
        let keys = match (reply.status, reply.body.as_array()) {
            (200, Some(keys)) => keys,
            _ => return Err(refusal(&reply)),
        };
        let same = |k: &&Value| {
            k["key"]
                .as_str()
                .is_some_and(|key| bare(key).is_some() && bare(key) == bare(public))
        };
        if let Some(found) = keys.iter().find(same) {
            let id = found["id"].as_u64();
            return id
                .map(|id| {
                    Some(Listed {
                        id,
                        read_only: found["read_only"] != false,
                        title: found["title"].as_str().unwrap_or("").to_string(),
                    })
                })
                .ok_or(KeyError::Other(String::new()));
        }
        if keys.is_empty() {
            return Ok(None);
        }
    }
    // not found is not gone: it may be on the next one
    Err(KeyError::Other(TOO_MANY.into()))
}

/// Whose a key on the forge is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Writer added it: it has the title Writer gives this one key.
    Writer,
    /// It was there before, by somebody's hand.
    User,
}

/// The title of a server's key: of this one alone, since Forgejo takes no second key of a title, and
/// since it is how Writer knows its own again.
pub fn title(server: &str, public: &str) -> String {
    let print = super::ssh::public_fingerprint(public);
    let short: String = print.chars().skip("SHA256:".len()).take(8).collect();
    format!("Writer: {server} ({short})")
}

/// Adds the key with write access and says whose it is. Repeating it is safe: one that is there and can
/// write is a success, and one that cannot is left alone.
pub fn add(
    http: &dyn Http,
    at: &ForgeRepo<'_>,
    title: &str,
    public: &str,
) -> Result<Owner, KeyError> {
    let body = json!({"title": title, "key": public.trim(), "read_only": false});
    let reply = at.call(http, "POST", "/keys", Some(body))?;
    if reply.status == 201 {
        return Ok(Owner::Writer);
    }
    let why = refusal(&reply);
    if reply.status != 422 {
        return Err(why);
    }
    match listed(http, at, public)? {
        None => Err(why),
        Some(there) if there.read_only => Err(KeyError::ReadOnly),
        // (an answer of before that got lost)
        Some(there) if there.title == title => Ok(Owner::Writer),
        Some(_) => Ok(Owner::User),
    }
}

/// Is the key on the forge, whoever added it?
pub fn is_there(http: &dyn Http, at: &ForgeRepo<'_>, public: &str) -> Result<bool, KeyError> {
    listed(http, at, public).map(|there| there.is_some())
}

/// Takes the key away that Writer added as `title`; one that is not there is gone already. `User`: it
/// is there by somebody's hand, and stays.
pub fn remove(
    http: &dyn Http,
    at: &ForgeRepo<'_>,
    title: &str,
    public: &str,
) -> Result<Owner, KeyError> {
    match listed(http, at, public)? {
        Some(there) if there.title != title => Ok(Owner::User),
        Some(there) => delete(http, at, there.id).map(|()| Owner::Writer),
        None => Ok(Owner::Writer),
    }
}

fn delete(http: &dyn Http, at: &ForgeRepo<'_>, id: u64) -> Result<(), KeyError> {
    let request = Request {
        method: "DELETE",
        url: at.url(&format!("/keys/{id}")),
        token: Some(at.token),
        body: None,
    };
    let reply = http.send(&request).map_err(KeyError::Other)?;
    match reply.status {
        200 | 204 | 404 => Ok(()),
        401 => Err(KeyError::SignIn),
        403 => Err(KeyError::NotAdmin),
        _ => Err(refusal(&reply)),
    }
}

/// Algorithm and key, without the comment (GitHub drops it).
fn bare(public: &str) -> Option<(&str, &str)> {
    let mut words = public.split_whitespace();
    Some((words.next()?, words.next()?))
}

/// What the forge says when it does not do it. The words are GitHub's and Forgejo's.
fn refusal(reply: &Reply) -> KeyError {
    let mut said: Vec<&str> = Vec::new();
    said.extend(reply.body["message"].as_str());
    let errors = reply.body["errors"].as_array().into_iter().flatten();
    said.extend(errors.filter_map(|e| e["message"].as_str().or(e.as_str())));
    let all = said.join(". ").to_ascii_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| all.contains(w));
    if says(&[
        "keys are disabled",
        "keys are not allowed",
        "disabled for this",
    ]) {
        return KeyError::Disallowed;
    }
    // (Forgejo says the same of a title)
    let of_the_key = !says(&["title", "same name"]);
    if of_the_key && says(&["already in use", "has been used", "already been used"]) {
        return KeyError::UsedElsewhere;
    }
    // the most particular of its words, on one line
    let word = said.last().map(|s| s.lines().next().unwrap_or(""));
    KeyError::Other(word.unwrap_or("").chars().take(200).collect())
}

#[cfg(test)]
#[path = "deploy_keys_tests.rs"]
pub(crate) mod tests;
