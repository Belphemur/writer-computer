//! The last settled route of Writer's tools per backend, kept in the app data folder (ADR
//! 2026-12-02, addendum "when the policy blocks the server, Claude is never told of Writer's MCP
//! tools"). An organization's policy is the same for every chat of the machine, so what one chat's
//! `init` (or the startup check, `route_probe`) learned decides how the next spawn is rendered:
//! `agent-route.json` is `{"claude": {"route": "mcp" | "policy" | "failed", "checked": <unix
//! seconds>}}`, other keys kept. Tauri-free. It holds no path and no text of the person's.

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
    }
}

fn route_of(word: &str) -> Option<Route> {
    Some(match word {
        "mcp" => Route::Mcp,
        "policy" => Route::Shell(Reason::Policy),
        "failed" => Route::Shell(Reason::Failed),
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
/// place that says where the memory, the check's scratch folder and the key files live.
pub fn dir_of(cli_dir: &Path) -> Option<&Path> {
    cli_dir.parent()
}

/// The remembered route of `backend`; `None` when nothing (or nothing readable) is there.
pub fn read(app_data: &Path, backend: &str) -> Option<Remembered> {
    let entry = load(app_data).get(backend)?.clone();
    Some(Remembered {
        route: route_of(entry.get("route")?.as_str()?)?,
        checked: entry.get("checked")?.as_u64()?,
    })
}

/// Remembers `route` for `backend`, stamped `now` (unix seconds). Atomic; an unreadable file is
/// replaced.
pub fn write(app_data: &Path, backend: &str, route: Route, now: u64) -> Result<(), String> {
    let mut all = load(app_data);
    all[backend] = json!({ "route": word(route), "checked": now });
    crate::plugins::write_atomic(app_data, FILE, all.to_string().as_bytes())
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

    #[test]
    fn a_route_is_kept_per_backend_and_read_back_with_its_time() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), "claude"), None);
        write(dir.path(), "claude", Route::Shell(Reason::Policy), 100).unwrap();
        write(dir.path(), "other", Route::Mcp, 5).unwrap();
        assert_eq!(
            read(dir.path(), "claude"),
            Some(Remembered {
                route: Route::Shell(Reason::Policy),
                checked: 100
            })
        );
        write(dir.path(), "claude", Route::Mcp, 200).unwrap();
        assert_eq!(read(dir.path(), "claude").unwrap().route, Route::Mcp);
        assert_eq!(read(dir.path(), "other").unwrap().checked, 5, "kept");
    }

    #[test]
    fn an_unreadable_file_is_nothing_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "not json").unwrap();
        assert_eq!(read(dir.path(), "claude"), None);
        write(dir.path(), "claude", Route::Shell(Reason::Failed), 1).unwrap();
        assert_eq!(
            read(dir.path(), "claude").unwrap().route,
            Route::Shell(Reason::Failed)
        );
        std::fs::write(
            dir.path().join(FILE),
            r#"{"claude":{"route":"x","checked":1}}"#,
        )
        .unwrap();
        assert_eq!(
            read(dir.path(), "claude"),
            None,
            "an unknown word says nothing"
        );
    }
}
