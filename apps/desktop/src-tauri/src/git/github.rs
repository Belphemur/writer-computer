//! The GitHub CLI as a forge: signed in when `gh auth status` succeeds, the token is `gh auth
//! token --hostname <host>` read at use, the repository is `gh repo create <name> --private` on
//! `gh`'s default host.

use super::forge::Forge;
use super::transport::{Exec, QUICK_TIMEOUT};

pub static FORGE: Forge = Forge {
    id: "gh",
    binary: "gh",
    version: &["--version"],
    site: "GitHub",
    label: "GitHub CLI",
    login: "gh auth login",
    install_url: "https://cli.github.com",
    expires: false,
    signed_in,
    token,
    accepts: |host, _| github_host(host),
    owner,
    api: |host| match host {
        "github.com" => "https://api.github.com".into(),
        // a host of GitHub's own cloud, else a GitHub Enterprise Server
        h if h.ends_with(".ghe.com") => format!("https://api.{h}"),
        h => format!("https://{h}/api/v3"),
    },
    default_host: Some("github.com"),
    value_options: &["--hostname", "-R", "--repo"],
    create: |_, name| {
        ["repo", "create", name, "--private"]
            .map(String::from)
            .to_vec()
    },
};

fn signed_in(exec: &Exec) -> Option<Vec<String>> {
    match exec.run(exec.tool(FORGE.binary, &["auth", "status"]), QUICK_TIMEOUT) {
        Ok(o) if o.ok() => Some(Vec::new()),
        _ => None,
    }
}

/// The token `gh` holds for `host`; never stored by Writer. The variables for an Enterprise Server
/// are left out: with them `gh` answers for every host.
fn token(exec: &Exec, host: &str) -> Option<String> {
    let mut cmd = exec.tool(FORGE.binary, &["auth", "token", "--hostname", host]);
    cmd.env_remove("GH_ENTERPRISE_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN");
    let out = exec.run(cmd, QUICK_TIMEOUT).ok()?;
    let token = out.stdout.trim();
    (out.ok() && !token.is_empty()).then(|| token.to_string())
}

/// `gh`'s token is for GitHub's hosts only.
fn github_host(host: &str) -> bool {
    host == "github.com" || host.ends_with(".github.com") || host.ends_with(".ghe.com")
}

/// The login of the account `gh` is signed in as.
fn owner(exec: &Exec, host: Option<&str>) -> Option<String> {
    let mut args = vec!["api", "user", "--jq", ".login"];
    if let Some(host) = host {
        args.extend(["--hostname", host]);
    }
    let out = exec
        .run(exec.tool(FORGE.binary, &args), QUICK_TIMEOUT)
        .ok()
        .filter(|o| o.ok())?;
    let login = out.stdout.trim();
    (!login.is_empty() && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .then(|| login.to_string())
}
