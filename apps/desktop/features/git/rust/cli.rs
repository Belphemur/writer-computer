//! `writer git:status`, `writer git:log` and `writer git:commit`: the engine of the app, headless
//! (ADR 2026-11-18, spec `SPECs/git-sync-spec.md` "Agents and CLI"). `git:status` and `git:log`
//! read; `git:commit` writes (a `user(...)` commit of the pending changes, the message from the
//! global `git.commit-message` setting). Tagged with the feature, so the CLI's one gate answers
//! "turned off" while `features.git.enabled` is false. Phase 1 has no remote: the status says so.

use crate::cli::args::Args;
use crate::cli::cmd_app;
use crate::cli::format::json_pretty;
use crate::cli::registry::{cmd, p, words, CommandSpec, NO_FLAGS, PATH};
use crate::cli::{CliError, Ctx};
use crate::config;
use crate::git::history::{self, Against, FileDiff};
use crate::git::sync as engine;
use crate::git::transport::{Exec, Helper};
use crate::git::{self, device, message, resolve, Change, Error};
use serde_json::json;

const FEATURE: Option<&str> = Some(super::runtime::ID);
/// On a server the history is in the host's own folder.
const IN_HOST: Option<&str> = Some(super::ipc::TOOL);
const GROUP: &str = "Git";

pub static COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        row: words("Checked version history", "Checking version history"),
        ..cmd!(
            "git:status",
            GROUP,
            "Show the vault's version history state: the files changed since the last version (read-only)",
            &[p("format", "text | json")],
            NO_FLAGS,
            &["text", "json"],
            Some("text"),
            reads,
            status_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        row: words("Listed versions of", "Listing versions of"),
        ..cmd!(
            "git:log",
            GROUP,
            "List the versions of a file, newest first: subject, type, scope, date, device, agent and model (read-only)",
            &[
                PATH,
                p("limit", "how many versions, default 20"),
                p("format", "text | json")
            ],
            NO_FLAGS,
            &["text", "json"],
            Some("text"),
            reads,
            log_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        row: words("Compared versions of", "Comparing versions of"),
        ..cmd!(
            "git:diff",
            GROUP,
            "Show what a version of a file changed: against its previous version (default), the file now or another version (read-only)",
            &[
                PATH,
                p("rev", "the version (an id from git:log), default the latest"),
                p("against", "parent | current | another version's id"),
                p("format", "text | json")
            ],
            NO_FLAGS,
            &["text", "json"],
            Some("text"),
            reads,
            diff_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        row: words("Showed a version of", "Showing a version of"),
        ..cmd!(
            "git:show",
            GROUP,
            "Print a file as it was in a version (read-only)",
            &[PATH, p("rev", "the version (an id from git:log)")],
            NO_FLAGS,
            &["text"],
            Some("text"),
            reads,
            show_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        own_version: true,
        row: words("Restored a version of", "Restoring a version of"),
        ..cmd!(
            "git:restore",
            GROUP,
            "Restore a file to a version as a new change (user(restore) commit); history is kept",
            &[PATH, p("rev", "the version (an id from git:log)")],
            NO_FLAGS,
            &["text"],
            Some("text"),
            destroys,
            restore_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        own_version: true,
        // without a remote it only saves a version: words true for both outcomes
        row: words("Ran version history sync", "Running version history sync"),
        ..cmd!(
            "git:sync",
            GROUP,
            "Sync with the remote: save a version, fetch, replay local versions on top, push. Without a remote it only saves a version. Through the running app when it is open, else here",
            &[],
            NO_FLAGS,
            &["text"],
            Some("text"),
            destroys,
            sync_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        own_version: true,
        row: words("Resolved a conflict in", "Resolving a conflict in"),
        ..cmd!(
            "git:resolve",
            GROUP,
            "Settle a conflicted file by taking a whole side: mine keeps the file as it is here, theirs takes the other device's version; for a binary, both keeps the conflict copy beside the file. Saved as a user(merge) version. git:status lists what is in conflict",
            &[PATH, p("take", "mine | theirs | both (binaries only)")],
            NO_FLAGS,
            &["text"],
            Some("text"),
            destroys,
            resolve_cmd
        )
    },
    CommandSpec {
        feature: FEATURE,
        in_host: IN_HOST,
        own_version: true,
        row: words("Saved a version", "Saving a version"),
        ..cmd!(
            "git:commit",
            GROUP,
            "Save a version now: commit the pending changes as a user(...) commit",
            &[],
            NO_FLAGS,
            &["text"],
            Some("text"),
            writes,
            commit_cmd
        )
    },
];

fn fail(e: Error) -> CliError {
    CliError::fail(match e {
        Error::NoIdentity | Error::NoServerIdentity => e.to_string(),
        Error::NotARepo => "this vault is not a Git repository".to_string(),
        other => other.to_string(),
    })
}

fn not_set_up() -> CliError {
    CliError::fail("version history is not set up for this vault: choose it in Settings > Git")
}

fn kind_of(c: &Change) -> (&'static str, String, Option<String>) {
    match c {
        Change::Add(p) => ("add", p.clone(), None),
        Change::Edit(p) => ("edit", p.clone(), None),
        Change::Delete(p) => ("delete", p.clone(), None),
        Change::Move { from, to } => ("move", to.clone(), Some(from.clone())),
    }
}

/// The LFS settings from the settings file (the same `Config` the app reads), with `git-lfs`
/// looked for as the app does, and only when the setting is on. The second value is that probe
/// (`None` while off).
fn lfs_setting(ctx: &Ctx) -> Result<(git::Lfs, Option<bool>), CliError> {
    let data_dir = ctx.env.data_dir()?;
    let cfg = super::runtime::Config::from_lookup(|k| config::read_global_value(&data_dir, k));
    let probe = cfg
        .lfs_on
        .then(|| Exec::new(ctx.env.spawner()).lfs_installed());
    Ok((
        git::Lfs::from_settings(cfg.lfs_on, cfg.lfs_threshold_mb, probe == Some(true)),
        probe,
    ))
}

/// The answer to `cli::versions`: versions are saved in this vault where the feature is on in the
/// settings file, the vault is set up and history is not paused; the large-file settings with it.
pub(super) fn versions_live(
    ctx: &Ctx,
    root: &std::path::Path,
) -> Result<Option<git::Lfs>, CliError> {
    let on = ctx
        .env
        .data_dir()
        .is_ok_and(|dir| crate::features::cli_enabled(&dir, super::runtime::ID));
    if !on || !git::is_set_up(root) || git::state::paused(root) {
        return Ok(None);
    }
    Ok(Some(lfs_setting(ctx)?.0))
}

/// `git lfs install --local` before a commit or sync, its failure said, never ignored.
fn install_lfs(ctx: &Ctx, root: &std::path::Path, lfs: git::Lfs, out: &mut String) {
    if let Err(e) = git::ensure_lfs(&Exec::new(ctx.env.spawner()), root, lfs) {
        out.push_str(&format!("warning: large files: {}\n", e.line));
    }
}

fn status_cmd(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let root = ctx.root()?;
    let (lfs, lfs_installed) = lfs_setting(ctx)?;
    let s = git::status(root, &git::IdentityCache::default(), true, lfs).map_err(fail)?;
    if format == "json" {
        let changed: Vec<_> = s
            .changes
            .iter()
            .map(|c| {
                let (kind, path, from) = kind_of(c);
                json!({ "kind": kind, "path": path, "from": from })
            })
            .collect();
        return Ok(json_pretty(&json!({
            "setUp": s.set_up,
            "paused": s.paused,
            "syncPaused": s.sync_paused,
            "remote": s.remote.url.as_deref().map_or("none".into(), crate::git::remote_url::display),
            "branch": s.remote.branch,
            "ahead": s.remote.ahead,
            "behind": s.remote.behind,
            "conflicted": s.conflicts.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
            "conflictedBinaries": s.copies.iter().map(|(f, c)| json!({ "path": f, "copy": c })).collect::<Vec<_>>(),
            "held": s.held.iter().map(|h| h.path.clone()).collect::<Vec<_>>(),
            "lastCommit": s.last_commit,
            "identityError": s.identity_error,
            "lfs": { "enabled": lfs.enabled, "installed": lfs_installed, "files": s.lfs_files },
            "tooLarge": s.too_large,
            "changed": changed,
        })) + "\n");
    }
    if !s.set_up {
        return Ok("not set up\nremote: none\n".into());
    }
    let mut out = String::new();
    if s.identity_error {
        out.push_str("error: set your git name and email\n");
    }
    out.push_str(if s.paused { "paused\n" } else { "active\n" });
    match &s.remote.url {
        None => out.push_str("remote: none\n"),
        Some(url) => {
            out.push_str(&format!(
                "remote: {}\n",
                crate::git::remote_url::display(url)
            ));
            if s.sync_paused {
                out.push_str("sync: paused\n");
            }
            out.push_str(&format!(
                "ahead: {}\nbehind: {}\n",
                s.remote.ahead, s.remote.behind
            ));
        }
    }
    for c in &s.conflicts {
        match &c.theirs_path {
            Some(other) => out.push_str(&format!("conflict: {} (renamed: {other})\n", c.path)),
            None => out.push_str(&format!("conflict: {}\n", c.path)),
        }
    }
    for (file, copy) in &s.copies {
        out.push_str(&format!(
            "conflict (binary): {file} (mine is kept as {copy})\n"
        ));
    }
    for h in &s.held {
        out.push_str(&format!("held back (looks like a token): {}\n", h.path));
    }
    out.push_str(&format!(
        "lfs: {}, {} file{} in LFS\n",
        if lfs.enabled { "on" } else { "off" },
        s.lfs_files,
        if s.lfs_files == 1 { "" } else { "s" }
    ));
    for f in &s.too_large {
        out.push_str(&format!("not versioned (too large): {f}\n"));
    }
    if s.changes.is_empty() {
        out.push_str("changed: none\n");
    } else {
        out.push_str(&format!("changed: {}\n", s.changes.len()));
        for c in &s.changes {
            let (kind, path, from) = kind_of(c);
            match from {
                Some(from) => out.push_str(&format!("  {kind} {from} -> {path}\n")),
                None => out.push_str(&format!("  {kind} {path}\n")),
            }
        }
    }
    Ok(out)
}

fn iso_day(secs: i64) -> String {
    // civil date from days since the epoch (UTC), so the output never depends on the machine's zone
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60
    )
}

fn log_cmd(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let root = ctx.root()?;
    let limit = match args.get("limit") {
        None => 20,
        Some(n) => n
            .parse::<usize>()
            .map_err(|_| CliError::Usage(format!("limit= takes a number, not \"{n}\"")))?,
    };
    let rel = match args.get("path") {
        Some(p) => Some(ctx.confine(p)?.rel),
        None => None,
    };
    let repo = git::Repo::open(root)
        .map_err(fail)?
        .ok_or_else(not_set_up)?;
    let entries = match &rel {
        // a file's log follows renames; the vault's log is every commit
        Some(rel) => repo
            .file_versions(rel, limit)
            .map_err(fail)?
            .into_iter()
            .map(|v| git::LogEntry {
                id: v.id,
                time: v.time,
                message: v.message,
            })
            .collect(),
        None => repo.log(None, limit).map_err(fail)?,
    };
    if format == "json" {
        let list: Vec<_> = entries
            .iter()
            .map(|e| {
                json!({
                    "rev": e.id,
                    "time": e.time,
                    "subject": e.message.subject,
                    "type": e.message.ty.map(message::Type::as_str),
                    "scope": e.message.scope.map(message::Scope::as_str),
                    "device": e.message.device,
                    "chat": e.message.chat,
                    "agent": e.message.agent,
                    "models": e.message.models,
                })
            })
            .collect();
        return Ok(json_pretty(&json!({ "path": rel, "versions": list })) + "\n");
    }
    if entries.is_empty() {
        return Ok("no versions\n".into());
    }
    Ok(entries
        .iter()
        .map(|e| {
            let kind = match (e.message.ty, e.message.scope) {
                (Some(t), Some(s)) => format!("{}({})", t.as_str(), s.as_str()),
                _ => "other".to_string(),
            };
            let mut line = format!(
                "{} {} {} {}",
                &e.id[..e.id.len().min(8)],
                iso_day(e.time),
                kind,
                e.message.subject
            );
            if let Some(d) = &e.message.device {
                line.push_str(&format!(" [device {d}]"));
            }
            if let Some(a) = &e.message.agent {
                line.push_str(&format!(" [agent {a}"));
                if !e.message.models.is_empty() {
                    line.push_str(&format!(" {}", e.message.models.join(", ")));
                }
                line.push(']');
            }
            line.push('\n');
            line
        })
        .collect())
}

fn commit_cmd(ctx: &Ctx, _args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let root = ctx.root()?;
    if !git::is_set_up(root) {
        return Err(not_set_up());
    }
    let data_dir = ctx.env.data_dir()?;
    let template = config::read_global_value(&data_dir, "git.commit-message")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| message::DEFAULT_TEMPLATE.to_string());
    let dev = device::name();
    let (lfs, _) = lfs_setting(ctx)?;
    let mut out = String::new();
    install_lfs(ctx, root, lfs, &mut out);
    // git's children (the signer) start on the caller's scope
    let exec = Exec::new(ctx.env.spawner());
    let committed = git::commit_user_with(
        root,
        &template,
        &git::template_ctx(&dev),
        &dev,
        lfs,
        git::ChatNotes::Commit,
        Some(&exec),
    )
    .map_err(fail)?;
    match committed {
        Some(id) => out.push_str(&format!("committed {}\n", &id[..id.len().min(8)])),
        None => out.push_str("nothing to commit\n"),
    }
    Ok(out)
}

fn repo_of(ctx: &Ctx) -> Result<(std::path::PathBuf, git::Repo), CliError> {
    let root = ctx.root()?.to_path_buf();
    if !git::is_set_up(&root) {
        return Err(not_set_up());
    }
    let repo = git::Repo::open_with(&root, lfs_setting(ctx)?.0)
        .map_err(fail)?
        .ok_or_else(not_set_up)?
        .with_exec(Exec::new(ctx.env.spawner()));
    Ok((root, repo))
}

fn path_arg(ctx: &Ctx, args: &Args) -> Result<String, CliError> {
    let p = args
        .get("path")
        .ok_or_else(|| CliError::Usage("path= is required".into()))?;
    Ok(ctx.confine(p)?.rel)
}

fn rev_arg(repo: &git::Repo, rel: &str, args: &Args) -> Result<String, CliError> {
    match args.get("rev") {
        Some(r) => Ok(r.to_string()),
        None => repo
            .file_versions(rel, 1)
            .map_err(fail)?
            .into_iter()
            .next()
            .map(|v| v.id)
            .ok_or_else(|| CliError::fail("this file has no versions")),
    }
}

/// Changed rows with three lines of context, gaps as `...`.
fn unified(rows: &[crate::text_diff::DiffRow]) -> String {
    use crate::text_diff::DiffRowKind::*;
    let near = |i: usize| {
        let (lo, hi) = (i.saturating_sub(3), (i + 4).min(rows.len()));
        rows[lo..hi].iter().any(|r| r.kind != Context)
    };
    let mut out = String::new();
    let mut gap = false;
    for (i, r) in rows.iter().enumerate() {
        if r.kind == Context && !near(i) {
            gap = true;
            continue;
        }
        if gap {
            out.push_str("...\n");
            gap = false;
        }
        let sign = match r.kind {
            Context => ' ',
            Add => '+',
            Del => '-',
        };
        out.push_str(&format!("{sign} {}\n", r.text));
    }
    out
}

fn diff_cmd(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let (root, repo) = repo_of(ctx)?;
    let rel = path_arg(ctx, args)?;
    let rev = rev_arg(&repo, &rel, args)?;
    let against = match args.get("against") {
        None | Some("parent") => Against::Parent,
        Some("current") => Against::Current,
        Some(other) => Against::Version(other.to_string()),
    };
    let diff = history::diff(&repo, &root, &rel, &rev, &against).map_err(fail)?;
    if format == "json" {
        return Ok(json_pretty(&serde_json::to_value(&diff).unwrap_or_default()) + "\n");
    }
    Ok(match diff {
        FileDiff::Text { diff }
            if diff
                .rows
                .iter()
                .all(|r| r.kind == crate::text_diff::DiffRowKind::Context) =>
        {
            "no changes\n".to_string()
        }
        FileDiff::Text { diff } => {
            let mut out = format!("+{} -{}", diff.added, diff.removed);
            if diff.formatting_only {
                out.push_str(" (formatting only)");
            }
            out.push('\n');
            out.push_str(&unified(&diff.rows));
            out
        }
        FileDiff::Image { before, after } => format!(
            "image: before {} bytes, after {} bytes\n",
            before.map_or(0, |p| p.size),
            after.map_or(0, |p| p.size)
        ),
        FileDiff::Binary {
            before_size,
            after_size,
        } => format!(
            "binary file: before {} bytes, after {} bytes\n",
            before_size.unwrap_or(0),
            after_size.unwrap_or(0)
        ),
    })
}

fn show_cmd(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let (_, repo) = repo_of(ctx)?;
    let rel = path_arg(ctx, args)?;
    let rev = rev_arg(&repo, &rel, args)?;
    let version = history::find(&repo, &rel, &rev).map_err(fail)?;
    let bytes = history::content(&repo, &version)
        .map_err(fail)?
        .ok_or_else(|| CliError::fail("the file was deleted in this version"))?;
    history::as_text(&bytes)
        .map(str::to_string)
        .ok_or_else(|| CliError::fail("this version is not a text file"))
}

fn restore_cmd(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let (root, repo) = repo_of(ctx)?;
    let rel = path_arg(ctx, args)?;
    let rev = args
        .get("rev")
        .ok_or_else(|| CliError::Usage("rev= is required".into()))?
        .to_string();
    let done = history::restore(&repo, &root, &rel, &rev, &device::name()).map_err(fail)?;
    Ok(if done.commit.is_empty() {
        format!("{} already holds that version\n", done.path)
    } else {
        format!("restored {}\n", done.path)
    })
}

/// `writer git:resolve`: through the running app when the vault is open there (its editors are
/// told and its write lock held, like the merge view's buttons), else here with the same engine.
fn resolve_cmd(ctx: &Ctx, args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let (root, _repo) = repo_of(ctx)?;
    let rel = path_arg(ctx, args)?;
    let take = args
        .get("take")
        .filter(|t| resolve::Take::parse(t).is_some())
        .ok_or_else(|| CliError::Usage("take=mine, take=theirs or take=both is required".into()))?;
    let call = super::ipc::ResolveArgs {
        path: rel.clone(),
        take: take.to_string(),
    };
    match cmd_app::call_app_typed::<super::ipc::ResolveReply, _>(
        ctx,
        "git:resolve",
        Some(&root),
        call,
    ) {
        Ok(reply) if reply.open => {
            return match reply.error {
                Some(e) => Err(CliError::fail(e)),
                None => Ok(format!("resolved {rel}\n")),
            };
        }
        Ok(_) | Err(CliError::NotRunning) if !ctx.env.in_app() => {}
        Ok(_) | Err(CliError::NotRunning) => return Err(CliError::fail(NOT_OPEN_IN_APP)),
        Err(e) => return Err(e),
    }
    let side = resolve::Take::parse(take).expect("checked above");
    resolve::take(
        &root,
        &rel,
        side,
        &device::name(),
        &crate::note_stamp::Stamping::system(),
        None,
    )
    .map_err(|e| CliError::fail(e.to_string()))?;
    Ok(format!("resolved {rel}\n"))
}

fn sync_line(v: &super::ipc::SyncReply) -> String {
    let mut out = format!(
        "synced: pushed {}, pulled {}\n",
        v.pushed.unwrap_or(0),
        v.pulled.unwrap_or(0)
    );
    if let Some(files) = &v.conflicted {
        for f in files {
            out.push_str(&format!("conflict: {f} (resolve it in Writer)\n"));
        }
    }
    out
}

/// `writer git:sync`: through the running app when the vault is open there (its scheduler owns the
/// run, a conflict reaches its panel), else here with the same engine.
fn sync_cmd(ctx: &Ctx, _args: &Args, _: &CommandSpec) -> Result<String, CliError> {
    let root = ctx.root()?.to_path_buf();
    if !git::is_set_up(&root) {
        return Err(not_set_up());
    }
    match cmd_app::call_app_typed::<super::ipc::SyncReply, _>(
        ctx,
        "git:sync",
        Some(&root),
        super::ipc::SyncArgs {},
    ) {
        Ok(reply) if reply.open => {
            if let Some(e) = reply.error {
                return Err(CliError::fail(e));
            }
            return Ok(sync_line(&reply));
        }
        // the headless run is for a `writer` process of its own: inside the app it would harden
        // the app's process and run outside the feature's scheduler
        Ok(_) | Err(CliError::NotRunning) if !ctx.env.in_app() => {}
        Ok(_) | Err(CliError::NotRunning) => return Err(CliError::fail(NOT_OPEN_IN_APP)),
        Err(e) => return Err(e),
    }
    headless_sync(ctx, &root)
}

/// What a tool served inside the app says when the vault's history is not the app's to run now.
const NOT_OPEN_IN_APP: &str = "Writer's version history is not running for this vault";

/// A headless sync runs with the user's own git setup only. When the remote is reached over
/// https and Writer holds a login for it (a saved token, or a forge CLI source) the sync needs
/// Writer's helper, which only the running app vouches for: refused, before git starts.
fn headless_login_check(root: &std::path::Path, token_saved: bool) -> Result<(), CliError> {
    match Helper::for_vault(root, std::path::PathBuf::new(), token_saved) {
        Some(_) => Err(CliError::fail(crate::git::transport::LOGIN_NEEDS_APP)),
        None => Ok(()),
    }
}

fn headless_sync(ctx: &Ctx, root: &std::path::Path) -> Result<String, CliError> {
    // the one place this is checked again: what follows changes the whole process
    if ctx.env.in_app() {
        return Err(CliError::fail(NOT_OPEN_IN_APP));
    }
    let data_dir = ctx.env.data_dir()?;
    let template = config::read_global_value(&data_dir, "git.commit-message")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| message::DEFAULT_TEMPLATE.to_string());
    let dev = device::name();
    let (lfs, _) = lfs_setting(ctx)?;
    let mut out = String::new();
    install_lfs(ctx, root, lfs, &mut out);
    let committed =
        git::commit_user(root, &template, &git::template_ctx(&dev), &dev, lfs).map_err(fail)?;
    if let Some(id) = &committed {
        out.push_str(&format!("committed {}\n", &id[..id.len().min(8)]));
    }
    let repo = git::Repo::open(root)
        .map_err(fail)?
        .ok_or_else(not_set_up)?;
    if !git::has_remote(&repo) {
        out.push_str("no remote: versions only\n");
        return Ok(out);
    }
    // this process reads whether a token is set: nobody may attach to it or read its memory
    crate::git::vouch::harden_process();
    // the headless CLI never vouches (it takes the caller's environment and `git`): a sync that
    // needs Writer's login is the app's to run
    let exec = Exec::new(ctx.env.spawner()).without_vouch();
    let service =
        crate::plugin_secrets::PluginSecrets::service_name(crate::index::paths::RELEASE_IDENTIFIER);
    // only whether the token is set, never its value
    let store =
        crate::plugin_secrets::PluginSecrets::new(crate::plugin_secrets::os_backend(service));
    headless_login_check(root, super::sync::token_in(&store))?;
    let outcome = engine::sync(
        root,
        &engine::Options {
            exec: &exec,
            helper: None,
            secrets: Vec::new(),
            device: &dev,
            unlocked: None,
            announce: None,
            stamping: crate::note_stamp::Stamping::system(),
        },
    );
    if let Some(e) = outcome.error {
        return Err(CliError::fail(match e {
            engine::Error::Transport(t) => t.line,
            other => other.to_string(),
        }));
    }
    let r = outcome.report;
    out.push_str(&format!(
        "synced: pushed {}, pulled {}\n",
        r.pushed, r.pulled
    ));
    for c in &r.conflicts {
        out.push_str(&format!(
            "conflict: {} (left as it is here; open Writer to resolve it)\n",
            c.path
        ));
    }
    for (file, copy) in &r.copies {
        out.push_str(&format!("kept both: {file} and {copy}\n"));
    }
    for h in &r.held {
        out.push_str(&format!("held back (looks like a token): {}\n", h.path));
    }
    for p in &r.refused {
        out.push_str(&format!("not written (protected path): {p}\n"));
    }
    for f in &r.lfs_missing {
        out.push_str(&format!("large file not downloaded: {f}\n"));
    }
    Ok(out)
}

#[cfg(test)]
mod login_tests {
    use super::*;
    use crate::features::scope::Spawner;

    fn repo_with_remote(url: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let env = crate::git::test_child::env(tmp.path(), &[]);
        let root = tmp.path().join("v");
        std::fs::create_dir_all(&root).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["remote", "add", "origin", url],
        ] {
            let out = crate::test_script::git()
                .args(&args)
                .current_dir(&root)
                .envs(env.iter().map(|(k, v)| (k, v)))
                .output()
                .unwrap();
            assert!(out.status.success());
        }
        tmp
    }

    /// A headless sync of an https remote that needs Writer's login is refused before git starts;
    /// one that needs none (no saved token, or a remote that is not https) goes on as before.
    #[test]
    fn a_headless_sync_that_needs_the_login_is_refused_and_one_that_does_not_goes_on() {
        if !crate::git::sync::tests::have_git() {
            return;
        }
        let https = repo_with_remote("https://example.invalid/o/r.git");
        let root = https.path().join("v");
        let err = headless_login_check(&root, true).unwrap_err();
        assert_eq!(err.text(), "Open Writer to sync with your login");
        assert!(headless_login_check(&root, false).is_ok());
        let ssh = repo_with_remote("git@example.invalid:o/r.git");
        assert!(headless_login_check(&ssh.path().join("v"), true).is_ok());
    }

    /// ADR 2026-12-15, review fix 5: a feature's command that panics inside the app answers a
    /// contained tool error and is reported once against that feature.
    #[test]
    fn an_in_app_feature_command_that_panics_is_contained_and_reported_against_its_feature() {
        if !crate::git::sync::tests::have_git() {
            return;
        }
        #[derive(Default)]
        struct Panics(std::sync::Mutex<Vec<Option<&'static str>>>);
        impl crate::cli::AppLink for Panics {
            fn call(
                &self,
                _: &crate::cli::Env,
                _: &str,
                _: Option<&std::path::Path>,
                _: crate::ipc::protocol::Routing,
                _: rmpv::Value,
            ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
                panic!("the app's side of the command fails");
            }
            fn command_panicked(&self, feature: Option<&'static str>) {
                self.0.lock().unwrap().push(feature);
            }
        }
        let tmp = repo_with_remote("git@example.invalid:o/r.git");
        let root = tmp.path().join("v");
        crate::git::ignore::ensure(&root).unwrap();
        let data = tempfile::tempdir().unwrap();
        let link = std::sync::Arc::new(Panics::default());
        let env = crate::cli::Env::for_chat(
            data.path().to_path_buf(),
            "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
            Spawner::refusing(),
            link.clone(),
        );
        let call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"git_sync","arguments":{}}});
        let reply =
            crate::cli::mcp::handle_in_band(&call, &root, &env, &root.to_string_lossy()).unwrap();
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert_eq!(
            reply["result"]["content"][0]["text"],
            crate::cli::mcp::CONTAINED
        );
        assert_eq!(*link.0.lock().unwrap(), [Some("git")]);
    }

    /// ADR 2026-12-15, review fix 1: inside the app a sync is the app's answer or an error, never
    /// the headless run (it would harden the app's process and run outside the scheduler).
    #[test]
    fn an_in_app_sync_the_app_does_not_run_is_an_error_never_a_headless_run() {
        if !crate::git::sync::tests::have_git() {
            return;
        }
        struct NotOpen;
        impl crate::cli::AppLink for NotOpen {
            fn call(
                &self,
                _: &crate::cli::Env,
                _: &str,
                _: Option<&std::path::Path>,
                _: crate::ipc::protocol::Routing,
                _: rmpv::Value,
            ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
                Ok(crate::ipc::protocol::to_wire(&json!({"open": false})).unwrap())
            }
        }
        let tmp = repo_with_remote("git@example.invalid:o/r.git");
        let root = tmp.path().join("v");
        crate::git::ignore::ensure(&root).unwrap();
        assert!(git::is_set_up(&root));
        let data = tempfile::tempdir().unwrap();
        let env = crate::cli::Env::for_chat(
            data.path().to_path_buf(),
            "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
            Spawner::refusing(),
            std::sync::Arc::new(NotOpen),
        );
        let argv = vec![format!("vault={}", root.display()), "git:sync".to_string()];
        let inv = crate::cli::args::parse(&argv).unwrap();
        let out = crate::cli::execute_invocation(&inv, &root, &env);
        assert_ne!(out.code, crate::cli::EXIT_OK);
        assert!(out.stderr.contains(NOT_OPEN_IN_APP), "{}", out.stderr);
    }

    /// The CLI decodes `git:sync` into its typed reply and renders from its fields.
    #[test]
    fn the_sync_cli_decodes_the_typed_reply() {
        use crate::features::git::ipc::SyncReply;
        struct SyncLink;
        impl crate::cli::AppLink for SyncLink {
            fn call(
                &self,
                _: &crate::cli::Env,
                cmd: &str,
                _: Option<&std::path::Path>,
                _: crate::ipc::protocol::Routing,
                _: rmpv::Value,
            ) -> Result<rmpv::Value, crate::ipc::client::ClientError> {
                assert_eq!(cmd, "git:sync");
                Ok(crate::ipc::protocol::to_wire(&SyncReply {
                    open: true,
                    pushed: Some(3),
                    pulled: Some(1),
                    conflicted: Some(vec!["Notes/a.md".into()]),
                    ..SyncReply::default()
                })
                .unwrap())
            }
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git")).unwrap();
        crate::git::ignore::ensure(root.path()).unwrap();
        let data = tempfile::tempdir().unwrap();
        let env = crate::cli::Env {
            app: std::sync::Arc::new(SyncLink),
            ..crate::cli::Env::for_tests(Some(data.path().to_path_buf()))
        };
        let ctx = crate::cli::Ctx::new(&env, root.path(), None);
        let spec = crate::cli::registry::find("git:sync").unwrap();
        let args = crate::cli::args::Args::new(vec![], vec![]);
        let out = sync_cmd(&ctx, &args, spec).unwrap();
        assert_eq!(
            out,
            "synced: pushed 3, pulled 1\nconflict: Notes/a.md (resolve it in Writer)\n"
        );
    }
}
