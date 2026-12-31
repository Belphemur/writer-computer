//! What the desktop knows of the forges by their host: the name to show, the page of a repository's
//! deploy keys, the words for adding one, and the host keys the forge publishes
//! (`forge_hosts.json`, read on the day it names and compared by
//! `scripts/check-forge-host-keys.py`). Only the desktop compares: an old server never decides with
//! an old list (ADR 2026-12-30, "sync a server's vault over SSH").

use super::deploy_keys::{Http, Request};
use super::forge::{self, Forge};
use super::remote_url::{RemoteUrl, Scheme};
use super::transport::Exec;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// The day the keys were read.
    #[cfg_attr(not(test), allow(dead_code))]
    read: String,
    forges: Vec<Known>,
}

/// One forge: a site, or (with no host) every other host of its CLI's kind.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Known {
    pub site: String,
    /// The [`Forge`] whose login opens it.
    cli: Option<String>,
    hosts: Vec<String>,
    /// How its other hosts end.
    suffix: Option<String>,
    /// Hosts that only answer SSH, with the one they are of.
    #[serde(default)]
    ssh: BTreeMap<String, String>,
    /// The deploy keys' page, after `https://<host>/<owner>/<repo>/`.
    page: String,
    add_hint: Option<String>,
    token_hint: Option<String>,
    /// The start of an address that gets through where port 22 is closed.
    other_port: Option<String>,
    published: Option<Published>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Published {
    /// Where it answers with these keys.
    at: Vec<(String, u16)>,
    /// Where a person reads them.
    #[cfg_attr(not(test), allow(dead_code))]
    source: String,
    /// Where they can be read now, as GitHub's `ssh_key_fingerprints`.
    live: Option<String>,
    fingerprints: Vec<String>,
}

static FILE: LazyLock<File> = LazyLock::new(|| {
    serde_json::from_str(include_str!("forge_hosts.json")).expect("forge_hosts.json")
});

/// What the scanned keys of a host are to the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Each is one the forge publishes.
    Published,
    /// Nobody Writer knows publishes this host's keys.
    Unknown,
    /// The forge publishes its keys, and one of these is none of them.
    Mismatch,
}

impl Known {
    pub fn add_hint(&self) -> &str {
        self.add_hint.as_deref().unwrap_or(ADD_HINT)
    }

    pub fn token_hint(&self) -> &str {
        self.token_hint.as_deref().unwrap_or(TOKEN_HINT)
    }

    pub fn forge(&self) -> Option<&'static Forge> {
        forge::by_id(self.cli.as_deref()?)
    }

    fn at(&self, host: &str) -> bool {
        self.hosts.iter().any(|h| h == host)
            || self.ssh.contains_key(host)
            || self.suffix.as_ref().is_some_and(|s| host.ends_with(s))
    }
}

/// The words where the forge is not known.
pub const ADD_HINT: &str = "Add it with write access.";
pub const TOKEN_HINT: &str = "Use a token that can write to this repository.";

/// The forge at `host`, known by its name alone.
pub fn by_host(host: &str) -> Option<&'static Known> {
    FILE.forges.iter().find(|k| k.at(host))
}

/// The forge at `host`: a known one, or the one of a CLI the user is signed in to there. `exec` runs
/// `fj` and `gh`; nothing goes over the network.
pub fn find(exec: &Exec, host: &str) -> Option<&'static Known> {
    by_host(host).or_else(|| {
        // `fj` lists its hosts; `gh` answers for a GitHub Enterprise Server it has a login of
        let signed_in = |f: &Forge| match (f.signed_in)(exec) {
            Some(hosts) if !hosts.is_empty() => hosts.iter().any(|h| h.eq_ignore_ascii_case(host)),
            Some(_) => (f.token)(exec, host).is_some(),
            None => false,
        };
        let forge = forge::FORGES.iter().rev().find(|f| signed_in(f))?;
        // the entry of the kind: the last, which has the least of its own
        FILE.forges
            .iter()
            .rfind(|k| k.cli.as_deref() == Some(forge.id))
    })
}

/// The web's host of an address: a forge may answer SSH on another one.
pub fn web_host(url: &RemoteUrl) -> String {
    let host = match url.scheme {
        Scheme::Https => url.authority(),
        _ => url.host(),
    };
    by_host(host)
        .and_then(|k| k.ssh.get(host).cloned())
        .unwrap_or_else(|| host.to_string())
}

/// The page of the repository's deploy keys; `None` for a forge Writer does not know.
pub fn keys_page(known: &Known, url: &RemoteUrl) -> Option<String> {
    let (owner, repo) = url.owner_repo()?;
    Some(format!(
        "https://{}/{owner}/{repo}/{}",
        web_host(url),
        known.page
    ))
}

/// The same repository's address for a network that closes port 22.
pub fn other_port(url: &RemoteUrl) -> Option<String> {
    let start = by_host(url.host())?.other_port.as_ref()?;
    let (owner, repo) = url.owner_repo()?;
    (!url.text().starts_with(start.as_str())).then(|| format!("{start}{owner}/{repo}.git"))
}

/// The published keys against all of `scanned`: one that is none of them is enough to doubt the
/// rest. With `http`, a list that says no is read again where the forge keeps it.
pub fn trust(http: Option<&dyn Http>, host: &str, port: u16, scanned: &[&str]) -> Trust {
    let at = |p: &&Published| p.at.iter().any(|(h, n)| h == host && *n == port);
    let Some(published) = FILE
        .forges
        .iter()
        .filter_map(|k| k.published.as_ref())
        .find(at)
    else {
        return Trust::Unknown;
    };
    let all_in = |list: &[String]| {
        !scanned.is_empty() && scanned.iter().all(|s| list.iter().any(|p| p == s))
    };
    let live = || {
        let url = published.live.clone()?;
        Some(live_keys(http?.send(&Request::get(url)).ok()?.body))
    };
    match all_in(&published.fingerprints) || live().is_some_and(|list| all_in(&list)) {
        true => Trust::Published,
        false => Trust::Mismatch,
    }
}

/// `{"ssh_key_fingerprints": {"SHA256_ED25519": "+DiY…"}}`.
fn live_keys(body: serde_json::Value) -> Vec<String> {
    let found = body["ssh_key_fingerprints"].as_object();
    found
        .into_iter()
        .flatten()
        .filter(|(name, _)| name.starts_with("SHA256_"))
        .filter_map(|(_, v)| v.as_str())
        .map(|v| format!("SHA256:{v}"))
        .collect()
}

#[cfg(test)]
#[path = "forge_hosts_tests.rs"]
mod tests;
