//! The last settled route of Writer's tools per backend, kept in the app data folder (ADR
//! 2026-12-02, addendum "when the policy blocks the server, Claude is never told of Writer's MCP
//! tools"). What one chat's `init` learned decides how the next spawn is rendered:
//! `agent-route.json` is `{"claude": {"route": "mcp" | "policy" | "failed", "transport":
//! "in-process", "checked": <unix seconds>, "cli": {"size", "mtime", "dev", "ino", "version"}}}`, other keys kept.
//! `cli` is the last version the backend's program file answered, by the file's size,
//! modification time, device and inode (`known_version`). Tauri-free. It holds no path and no text of the person's.
//!
//! A route is remembered for the transport it was learned on (`McpWiring::transport`, ADR
//! 2026-12-15 point 7): an entry of another transport, or of none (the stdio days), says nothing
//! and is overwritten at the next settle, so a "blocked" learned for a stdio server never renders
//! an in-process chat for the shell.

use super::tool_route::{Reason, Route};
use serde_json::{json, Value};
use std::path::Path;

const FILE: &str = "agent-route.json";

/// What a backend's entry says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remembered {
    pub route: Route,
    /// Unix seconds of the last settle.
    pub checked: u64,
}

fn word(route: Route) -> &'static str {
    match route {
        Route::Mcp => "mcp",
        Route::Shell(Reason::Policy) => "policy",
        Route::Shell(Reason::Failed) => "failed",
        Route::Shell(Reason::Shadowed) => "shadowed",
    }
}

fn route_of(word: &str) -> Option<Route> {
    Some(match word {
        "mcp" => Route::Mcp,
        "policy" => Route::Shell(Reason::Policy),
        "failed" => Route::Shell(Reason::Failed),
        "shadowed" => Route::Shell(Reason::Shadowed),
        _ => return None,
    })
}

fn load(app_data: &Path) -> Value {
    std::fs::read_to_string(app_data.join(FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// The app data folder of the launcher folder `<app data>/bin` (`cli_launcher::shared_dir`): the one
/// place that says where the memory lives and the app data an in-process tool reads.
pub fn dir_of(cli_dir: &Path) -> Option<&Path> {
    cli_dir.parent()
}

/// The remembered route of `backend` for `transport`; `None` when nothing (or nothing readable, or
/// nothing of that transport) is there.
pub fn read(app_data: &Path, backend: &str, transport: &str) -> Option<Remembered> {
    let entry = load(app_data).get(backend)?.clone();
    if entry.get("transport")?.as_str()? != transport {
        return None;
    }
    Some(Remembered {
        route: route_of(entry.get("route")?.as_str()?)?,
        checked: entry.get("checked")?.as_u64()?,
    })
}

/// Remembers `route` for `backend` on `transport`, stamped `now` (unix seconds). Atomic; an
/// unreadable file is replaced.
pub fn write(
    app_data: &Path,
    backend: &str,
    transport: &str,
    route: Route,
    now: u64,
) -> Result<(), String> {
    let _one = FILE_LOCK.lock();
    let mut all = load(app_data);
    // the backend's entry is changed in place: what else it holds (`cli`, a key of a later
    // version) stays
    let entry = entry_of(&mut all, backend);
    entry["route"] = json!(word(route));
    entry["transport"] = json!(transport);
    entry["checked"] = json!(now);
    crate::plugins::write_atomic(app_data, FILE, all.to_string().as_bytes())
}

/// One reader-and-writer of the file at a time in this process: a route's write and a version's
/// (`known_version`) each load, change and write the whole file, so neither loses the other's key.
static FILE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// The backend's entry of `all`, made an object when it is not one.
fn entry_of<'a>(all: &'a mut Value, backend: &str) -> &'a mut Value {
    if !all.get(backend).is_some_and(Value::is_object) {
        all[backend] = json!({});
    }
    &mut all[backend]
}

/// The key of the backend's entry that holds the last version its program file answered.
const CLI: &str = "cli";

/// A program file as the memory knows it: its size, modification time (unix seconds), device and
/// inode (PR #70: another file of the same size and time is not it), never its path.
fn file_identity(program: &Path) -> Option<Value> {
    // the file the path leads to (a link followed), as the filesystem knows it
    let meta = std::fs::metadata(program).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0u64, 0u64);
    Some(json!({ "size": meta.len(), "mtime": mtime, "dev": dev, "ino": ino }))
}

/// The version of `backend`'s program to launch with (the maintainer's decision of 2026-12-15,
/// "old asks, timeout doesn't"): the one the probe read (`probed`), remembered for that file, or,
/// when the probe read none (it timed out, or the answer had none), the last one this same file
/// (same size, modification time, device and inode; never its path) gave. `None` when neither is known: a new or changed file
/// with a slow first probe takes the stricter path for this spawn, and `init`'s `cli_version`
/// corrects the next one. A failed write is logged and changes nothing.
pub fn known_version(
    app_data: &Path,
    backend: &str,
    program: Option<&Path>,
    probed: Option<String>,
) -> Option<String> {
    let Some(identity) = program.and_then(file_identity) else {
        return probed;
    };
    let _one = FILE_LOCK.lock();
    let mut all = load(app_data);
    let seen = all.get(backend).and_then(|e| e.get(CLI));
    // every part of the identity must match: an entry written before the device and inode were
    // kept matches nothing, and the next probe that answers replaces it
    let same_file = |c: &Value| {
        ["size", "mtime", "dev", "ino"]
            .iter()
            .all(|k| c.get(k).is_some() && c.get(k) == identity.get(k))
    };
    let Some(version) = probed else {
        return seen
            .filter(|c| same_file(c))
            .and_then(|c| c.get("version")?.as_str().map(str::to_string));
    };
    let kept = seen.is_some_and(|c| {
        same_file(c) && c.get("version").and_then(Value::as_str) == Some(version.as_str())
    });
    if !kept {
        let mut cli = identity;
        cli["version"] = json!(version);
        entry_of(&mut all, backend)[CLI] = cli;
        if let Err(e) = crate::plugins::write_atomic(app_data, FILE, all.to_string().as_bytes()) {
            log::warn!(target: "agent", "agent: the program's version could not be remembered: {e}");
        }
    }
    Some(version)
}

/// The clock of [`write`].
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = crate::agent::mcp_wiring::IN_PROCESS;

    #[test]
    fn a_route_is_kept_per_backend_and_read_back_with_its_time() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), "claude", T), None);
        write(dir.path(), "claude", T, Route::Shell(Reason::Policy), 100).unwrap();
        write(dir.path(), "other", T, Route::Mcp, 5).unwrap();
        assert_eq!(
            read(dir.path(), "claude", T),
            Some(Remembered {
                route: Route::Shell(Reason::Policy),
                checked: 100
            })
        );
        write(dir.path(), "claude", T, Route::Mcp, 200).unwrap();
        assert_eq!(read(dir.path(), "claude", T).unwrap().route, Route::Mcp);
        // every reason reads back as itself
        for reason in [Reason::Policy, Reason::Failed, Reason::Shadowed] {
            write(dir.path(), "x", T, Route::Shell(reason), 1).unwrap();
            assert_eq!(
                read(dir.path(), "x", T).unwrap().route,
                Route::Shell(reason)
            );
        }
        assert_eq!(read(dir.path(), "other", T).unwrap().checked, 5, "kept");
    }

    /// The maintainer's decision of 2026-12-15 ("old asks, timeout doesn't"): the last version a
    /// program file answered is kept by that file's size and modification time (no path), reused
    /// when a probe of the same file reads none, never for a changed file, and a route write keeps
    /// it.
    #[test]
    fn the_last_version_a_program_file_gave_is_kept_for_that_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let program = d.join("claude");
        std::fs::write(&program, "one").unwrap();
        assert_eq!(
            known_version(d, "claude", Some(&program), None),
            None,
            "nothing seen"
        );
        assert_eq!(
            known_version(d, "claude", Some(&program), Some("2.1.346".into())).as_deref(),
            Some("2.1.346")
        );
        write(d, "claude", T, Route::Mcp, 1).unwrap();
        assert_eq!(
            known_version(d, "claude", Some(&program), None).as_deref(),
            Some("2.1.346"),
            "a slow probe of the same file"
        );
        assert_eq!(known_version(d, "other", Some(&program), None), None);
        assert_eq!(
            read(d, "claude", T).unwrap().route,
            Route::Mcp,
            "the route kept too"
        );
        let text = std::fs::read_to_string(d.join(FILE)).unwrap();
        assert!(!text.contains(&*d.to_string_lossy()), "no path: {text}");
        // another file (an update): its size changed, the old version is not its own
        std::fs::write(&program, "a longer one").unwrap();
        assert_eq!(known_version(d, "claude", Some(&program), None), None);
    }

    /// PR #70 (Qodo, thread 2): another program file of the same size and modification time (a
    /// second install, a copy that kept the time) is not the remembered one: the file's device and
    /// inode are part of its identity (still no path).
    #[test]
    fn a_different_file_of_the_same_size_and_time_is_not_the_remembered_one() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let (a, b) = (d.join("a-claude"), d.join("b-claude"));
        std::fs::write(&a, "same").unwrap();
        std::fs::write(&b, "same").unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        for f in [&a, &b] {
            std::fs::File::options()
                .write(true)
                .open(f)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        known_version(d, "claude", Some(&a), Some("2.1.346".into()));
        assert_eq!(
            known_version(d, "claude", Some(&a), None).as_deref(),
            Some("2.1.346")
        );
        assert_eq!(known_version(d, "claude", Some(&b), None), None);
        let text = std::fs::read_to_string(d.join(FILE)).unwrap();
        assert!(!text.contains("a-claude"), "no path: {text}");
    }

    /// Review #3, #4: a route's write and a version's never lose each other's key (one lock in
    /// the process), and a key of the backend's entry Writer does not know survives a write.
    #[test]
    fn writes_of_the_route_and_the_version_keep_each_other_and_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        std::fs::write(
            d.join(FILE),
            r#"{"claude":{"route":"mcp","transport":"in-process","checked":1,"later":7}}"#,
        )
        .unwrap();
        let program = d.join("claude");
        std::fs::write(&program, "x").unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..200 {
                    write(&d, "claude", T, Route::Mcp, i).unwrap();
                }
            });
            s.spawn(|| {
                for i in 0..200 {
                    known_version(&d, "claude", Some(&program), Some(format!("2.1.{i}")));
                }
            });
        });
        let all = load(&d);
        assert_eq!(all["claude"]["later"], 7, "{all}");
        assert_eq!(all["claude"]["cli"]["version"], "2.1.199", "{all}");
        assert_eq!(all["claude"]["checked"], 199, "{all}");
    }

    #[test]
    fn an_unreadable_file_is_nothing_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "not json").unwrap();
        assert_eq!(read(dir.path(), "claude", T), None);
        write(dir.path(), "claude", T, Route::Shell(Reason::Failed), 1).unwrap();
        assert_eq!(
            read(dir.path(), "claude", T).unwrap().route,
            Route::Shell(Reason::Failed)
        );
        std::fs::write(
            dir.path().join(FILE),
            r#"{"claude":{"route":"x","transport":"in-process","checked":1}}"#,
        )
        .unwrap();
        assert_eq!(
            read(dir.path(), "claude", T),
            None,
            "an unknown word says nothing"
        );
    }

    /// ADR 2026-12-15 point 7: an entry of the stdio days (no transport) or of another transport is
    /// ignored, and the next settle overwrites it with this transport's.
    #[test]
    fn an_entry_of_another_or_no_transport_is_ignored_and_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            r#"{"claude":{"route":"policy","checked":7},"other":{"x":1}}"#,
        )
        .unwrap();
        assert_eq!(read(dir.path(), "claude", T), None, "no transport");
        write(
            dir.path(),
            "claude",
            "stdio",
            Route::Shell(Reason::Policy),
            8,
        )
        .unwrap();
        assert_eq!(read(dir.path(), "claude", T), None, "another transport");
        assert!(read(dir.path(), "claude", "stdio").is_some());
        write(dir.path(), "claude", T, Route::Mcp, 9).unwrap();
        let entry = &load(dir.path())["claude"];
        assert_eq!(entry["transport"], T);
        assert_eq!(read(dir.path(), "claude", T).unwrap().route, Route::Mcp);
        assert_eq!(load(dir.path())["other"]["x"], 1, "other keys kept");
    }
}
