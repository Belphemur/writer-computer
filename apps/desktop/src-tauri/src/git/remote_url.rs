//! The one reading of a remote's URL (ADR 2026-12-30 "sync a server's vault over SSH", decision 4):
//! its scheme, login, host, port and path, what a desktop and a headless host accept, and the forms the
//! rest of Writer needs of it. Nothing else in `git/` cuts a remote URL apart (`transport::sanitize` is a
//! scrubber of text that may hold one). Pure.

use super::transport::sanitize;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Https,
    Ssh,
    Git,
    /// `file://`, or a path.
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    pub scheme: Scheme,
    /// The login before the `@`, a password included.
    user: Option<String>,
    /// Host and port as written, in lower case.
    authority: String,
    /// What follows the authority, with its first `/` (none in the `host:path` form).
    path: String,
    text: String,
}

const NOT_A_URL: &str = "That is not a remote URL";
/// The one line for a remote a headless host does not talk to.
pub const SERVER_TAKES: &str = "Use an https:// or git@ address";
/// Who logs in on a forge over SSH.
const SSH_USER: &str = "git";
const SSH_PORT: u16 = 22;
/// How a remote's path may end.
const SUFFIX: &str = ".git";

impl RemoteUrl {
    /// `text` cut apart, with no judgement of its parts; `None` for what is no remote's form.
    pub fn read(text: &str) -> Option<RemoteUrl> {
        let text = text.trim();
        let make = |scheme, login: &str, path: &str| {
            let (user, authority) = match login.rsplit_once('@') {
                Some((user, host)) => (Some(user.to_string()), host),
                None => (None, login),
            };
            Some(RemoteUrl {
                scheme,
                user,
                authority: authority.to_ascii_lowercase(),
                path: path.to_string(),
                text: text.to_string(),
            })
        };
        if let Some((scheme, rest)) = text.split_once("://") {
            let scheme = match scheme {
                "https" => Scheme::Https,
                "ssh" => Scheme::Ssh,
                "git" => Scheme::Git,
                "file" => Scheme::File,
                _ => return None,
            };
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            return make(scheme, &rest[..end], &rest[end..]);
        }
        if text.starts_with('/') {
            return make(Scheme::File, "", text);
        }
        // `git@host:owner/repo.git`
        let (login, path) = text.split_once(':')?;
        let named = !login.is_empty() && !login.contains('/');
        (named && !path.is_empty() && !path.starts_with(':'))
            .then(|| make(Scheme::Ssh, login, path))?
    }

    /// A remote URL a desktop accepts: SSH (`git@host:owner/repo`, `ssh://`), HTTPS, `git://`, a
    /// `file://` URL or an absolute path. Refused: an option (leading `-`), a password in the URL (the
    /// token goes in Sign in, not in the vault's `.git/config`), whitespace and other schemes.
    pub fn parse(text: &str) -> Result<RemoteUrl, &'static str> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Enter a remote URL");
        }
        if text.starts_with('-') || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(NOT_A_URL);
        }
        let url = RemoteUrl::read(text)
            // `host:path` without a login may be anything
            .filter(|u| u.scheme != Scheme::Ssh || text.contains("://") || u.user.is_some())
            .ok_or("Use an https, ssh or git@ URL")?;
        if text.contains("://") && url.scheme != Scheme::File && url.has_password() {
            return Err("Remove the password from the URL; add a token under Sign in");
        }
        Ok(url)
    }

    /// A remote URL a headless host talks to: `https` with no login in it (that is the token's, which is
    /// never written down here), or SSH with a user and no password. `file` and a path would read the
    /// server's own disk, and everything else is a program git would start.
    pub fn for_server(text: &str) -> Result<RemoteUrl, String> {
        let mut url = RemoteUrl::read(text)
            .filter(|u| matches!(u.scheme, Scheme::Https | Scheme::Ssh))
            .ok_or(SERVER_TAKES)?;
        if url.scheme == Scheme::Https && url.user.is_some() {
            return Err("Remove the login from the URL; add a token instead".into());
        }
        if url.has_password() {
            return Err("Remove the password from the URL".into());
        }
        let host = url.host();
        let named = host.starts_with(|c: char| c.is_ascii_alphanumeric())
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
        let ported = match url.authority.split_once(':') {
            None => true,
            Some((_, port)) => {
                port.bytes().all(|b| b.is_ascii_digit())
                    && port.parse::<u16>().is_ok_and(|p| p != 0)
            }
        };
        let user_ok = url.user.as_deref().is_none_or(|u| {
            !u.is_empty()
                && !u.starts_with('-')
                && u.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        });
        let path_ok = !url.path.trim_start_matches('/').starts_with('-')
            && !url
                .path
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '\'' | '"'));
        if !(named && ported && user_ok && path_ok) {
            return Err(NOT_A_URL.into());
        }
        if url.scheme == Scheme::Ssh {
            if url.path.trim_matches('/').is_empty() {
                return Err(NOT_A_URL.into());
            }
            if !host.contains('.') {
                // most likely a name of the user's own `~/.ssh/config`, which the server has not
                return Err(format!(
                    "The server does not know \u{201c}{host}\u{201d}. Type the full address."
                ));
            }
            if url.user.is_none() {
                // else `ssh` would log in as the server's own user
                url.text = match url.text.strip_prefix("ssh://") {
                    Some(rest) => format!("ssh://{SSH_USER}@{rest}"),
                    None => format!("{SSH_USER}@{}", url.text),
                };
                url.user = Some(SSH_USER.into());
            }
        }
        Ok(url)
    }

    fn has_password(&self) -> bool {
        self.user.as_deref().is_some_and(|u| u.contains(':'))
    }

    /// The URL as it was given (with the user a server adds).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Host and port, in lower case.
    pub fn authority(&self) -> &str {
        &self.authority
    }

    pub fn host(&self) -> &str {
        self.authority.split(':').next().unwrap_or("")
    }

    /// The port `ssh` connects to.
    pub fn ssh_port(&self) -> u16 {
        self.authority
            .split_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .unwrap_or(SSH_PORT)
    }

    /// The host of an `https` URL (lower case, no user, port kept), `None` for any other kind.
    pub fn https_host(&self) -> Option<&str> {
        (self.scheme == Scheme::Https && !self.authority.is_empty()).then_some(&self.authority)
    }

    /// The path without its slashes and its `.git`.
    fn repo_path(&self) -> &str {
        let path = self.path.trim_matches('/');
        path.strip_suffix(SUFFIX).unwrap_or(path)
    }

    /// The repository of an SSH address, however it is written. The port is part of it: another one can
    /// be another forge.
    pub fn repo_id(&self) -> String {
        format!("{}:{}/{}", self.host(), self.ssh_port(), self.repo_path())
    }

    /// Owner and repository of a URL that names just these.
    pub fn owner_repo(&self) -> Option<(&str, &str)> {
        let (owner, repo) = self.repo_path().split_once('/')?;
        let plain = |s: &str| {
            !matches!(s, "" | "." | "..")
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        (plain(owner) && plain(repo)).then_some((owner, repo))
    }

    /// The same repository over SSH, when its host serves both on the usual ports.
    pub fn as_ssh(&self) -> String {
        match self.scheme {
            Scheme::Ssh => self.text.clone(),
            _ => format!("{SSH_USER}@{}:{}.git", self.host(), self.repo_path()),
        }
    }

    /// The same repository over `https`, likewise.
    pub fn as_https(&self) -> String {
        match self.scheme {
            Scheme::Https => format!("https://{}{}", self.authority, self.path),
            _ => self.https_at(self.host()),
        }
    }

    /// The same repository over `https` on the host `web`.
    pub fn https_at(&self, web: &str) -> String {
        format!("https://{web}/{}.git", self.repo_path())
    }

    /// A short, display-safe name: host and path, no scheme and no user.
    pub fn display(&self) -> String {
        let path = self.path.trim_end_matches(SUFFIX);
        let slash = match self.text.contains("://") || path.starts_with('/') {
            true => "",
            false => "/",
        };
        format!("{}{slash}{path}", self.authority)
    }

    /// The LFS server of an HTTPS remote, derived the way git-lfs derives it
    /// (`<remote>.git/info/lfs`), without the login the URL may have: it becomes an argument, which
    /// every user of the machine can read. SSH remotes authenticate through `git-lfs-authenticate` and
    /// `file://` ones use git-lfs's own local transfer: neither gets an endpoint pinned on a desktop.
    pub fn lfs_endpoint(&self) -> Option<String> {
        let url = self.as_https();
        let url = url.trim_end_matches('/');
        (self.scheme == Scheme::Https).then(|| match url.ends_with(SUFFIX) {
            true => format!("{url}/info/lfs"),
            false => format!("{url}.git/info/lfs"),
        })
    }
}

/// [`RemoteUrl::https_host`] of a text.
pub fn https_host(url: &str) -> Option<String> {
    RemoteUrl::read(url)?.https_host().map(String::from)
}

/// [`RemoteUrl::display`] of a text; one that is no remote's form is shown as it is, its logins gone.
pub fn display(url: &str) -> String {
    RemoteUrl::read(url).map_or_else(|| sanitize(url, Path::new(""), &[]), |u| u.display())
}

#[cfg(test)]
#[path = "remote_url_tests.rs"]
mod tests;
