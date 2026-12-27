//! The Tauri half of the secret-entry window (`secret_entry`, ADR 2026-12-02 addendum 3, point 4):
//! the window itself and its three commands, `plugin:secret-entry|info`, `submit` and `cancel`.
//!
//! They are a plugin of their own so that ONLY the capability `capabilities/secret-entry.json`
//! grants them, to windows labelled `secret-entry-*`; no main window's capability lists them. Each
//! one also checks the calling window's label against the request it was opened for. The page the
//! window loads (`secret-entry.html`) imports no plugin host (a test pins its import graph). The
//! value moves from that page to where the request sends it (the keyring, or the server it is for) in
//! `submit` and goes nowhere else; the window that asked hears `secret-entry:done` with a name and a
//! flag, or `secret-entry:failed` with a name and a reason when the save fails after its window was
//! cancelled.

use super::blocking;
use super::confirm::ConfirmPort;
use crate::error::AppError;
use crate::plugin_secrets::PluginSecrets;
use crate::secret_entry::{
    Ctx, Entries, Info, Request, Saved, DONE_EVENT, FAILED_EVENT, LABEL_PREFIX, PAGE,
};
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// The window's size: a name, a value, two buttons and a few lines.
const WIDTH: f64 = 460.0;
const HEIGHT: f64 = 360.0;

fn refused(m: impl Into<String>) -> AppError {
    AppError::Refused(m.into())
}

/// The done-callback that tells `opener` (a window label) a value was stored: an event with the
/// name and whether it replaced one, never the value.
pub fn tell_opener<R: Runtime>(
    app: AppHandle<R>,
    opener: String,
) -> Box<dyn FnOnce(&Saved) + Send> {
    Box::new(move |saved| {
        let _ = app.emit_to(opener.as_str(), DONE_EVENT, saved);
    })
}

/// Opens the window for `request`. A window the same opener left open is closed first. The window
/// is a child of the opener where the platform has them, so it stays in front of it.
pub fn open<R: Runtime>(app: &AppHandle<R>, request: Request) -> Result<(), AppError> {
    let label = Entries::new_label();
    let opener = app.get_webview_window(&request.opener);
    for stale in app.state::<Entries>().register(label.clone(), request) {
        if let Some(w) = app.get_webview_window(&stale) {
            let _ = w.destroy();
        }
    }
    let mut builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(PAGE.into()))
        .title("Writer secret")
        .inner_size(WIDTH, HEIGHT)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .center()
        .focused(true);
    if let Some(parent) = opener.as_ref() {
        builder = builder
            .parent(parent)
            .map_err(|e| AppError::Io(e.to_string()))?;
    }
    let window = match builder.build() {
        Ok(w) => w,
        Err(e) => {
            app.state::<Entries>().cancel(&label);
            return Err(AppError::Io(e.to_string()));
        }
    };
    // closing the window by any means is a cancel (`Entries::cancel`)
    let handle = app.clone();
    let closing = label.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            handle.state::<Entries>().cancel(&closing);
        }
    });
    Ok(())
}

/// The window's own question: what it is asked to do, never a value. Refused to any window that is
/// not an open entry window.
#[tauri::command]
async fn info<R: Runtime>(webview: tauri::Webview<R>, app: AppHandle<R>) -> Result<Info, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        app.state::<Entries>()
            .info(&label, &app.state::<PluginSecrets>())
            .map_err(refused)
    })
    .await
}

/// Stores the value the window holds (or the one that came with the request). Blocking, because
/// the native confirmation waits for the person. On success the window closes and the opener
/// hears the name; on any refusal the window stays and shows the message.
#[tauri::command]
async fn submit<R: Runtime>(
    name: Option<String>,
    value: Option<String>,
    webview: tauri::Webview<R>,
    app: AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    let consumers = crate::features::live_secret_consumers(&app);
    let closing = label.clone();
    let handle = app.clone();
    blocking(move || {
        let entries = app.state::<Entries>();
        let store = app.state::<PluginSecrets>();
        let confirm = app.state::<ConfirmPort>();
        let ctx = Ctx {
            store: &store,
            confirm: &*confirm.0,
            // the agent's consumer, from the registry of the live features (none while the Python
            // feature is off: an entry for the agent is then refused)
            agent: consumers
                .iter()
                .find(|c| c.id == crate::secret_consumers::AGENT),
            feature_set: &|id, key, value| {
                crate::features::secrets::set_secret(&app, id, key, value)
                    .map_err(|e| e.to_string())
            },
            failed: &|opener, failed| {
                let _ = app.emit_to(opener, FAILED_EVENT, failed);
            },
        };
        entries
            .submit(&label, name, value, &ctx)
            .map(|saved| {
                log::info!(
                    "secret entry: stored a secret (replaced={})",
                    saved.replaced
                )
            })
            .map_err(refused)
    })
    .await?;
    if let Some(w) = handle.get_webview_window(&closing) {
        let _ = w.destroy();
    }
    Ok(())
}

/// The window's Cancel: nothing is stored, unless a save is already under way.
#[tauri::command]
async fn cancel<R: Runtime>(webview: tauri::Webview<R>, app: AppHandle<R>) -> Result<(), AppError> {
    let label = webview.label().to_string();
    if !label.starts_with(LABEL_PREFIX) {
        return Err(refused("not a secret-entry window"));
    }
    app.state::<Entries>().cancel(&label);
    let _ = webview.window().destroy();
    Ok(())
}

/// The plugin, registered once at startup, with the [`Entries`] it keeps.
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::<R>::new(super::secret_entry_manifest::PLUGIN)
        .invoke_handler(tauri::generate_handler![info, submit, cancel])
        .setup(|app, _| {
            app.manage(Entries::default());
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::super::secret_entry_manifest::{COMMANDS, PLUGIN};
    use serde_json::Value;
    use std::path::Path;

    fn capability(rel: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("capabilities")
            .join(rel);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    /// `*` at the end of a window pattern is the only wildcard Tauri's window patterns use.
    fn matches(pattern: &str, label: &str) -> bool {
        match pattern.strip_suffix('*') {
            Some(prefix) => label.starts_with(prefix),
            None => pattern == label,
        }
    }

    /// ADR 2026-12-02, addendum 3, point 4: the entry window has its own capability, with only its
    /// own three commands and nothing from core, the dialog, the store or the clipboard.
    #[test]
    fn the_entry_window_has_its_own_capability_with_only_the_commands_it_needs() {
        let cap = capability("secret-entry.json");
        assert_eq!(strings(&cap["windows"]), ["secret-entry-*"]);
        let mut want: Vec<String> = COMMANDS
            .iter()
            .map(|c| format!("{PLUGIN}:allow-{c}"))
            .collect();
        // the one thing it may do with the clipboard: empty it after a paste it took
        want.push("clipboard-manager:allow-clear".into());
        assert_eq!(strings(&cap["permissions"]), want);
        assert!(
            strings(&cap["permissions"])
                .iter()
                .all(|p| !p.starts_with("clipboard-manager:allow-read")
                    && !p.starts_with("clipboard-manager:allow-write")),
            "no read and no write of the clipboard"
        );
        assert_eq!(COMMANDS, ["info", "submit", "cancel"]);
        // the labels the code opens are the ones the capability names
        assert!(matches(
            "secret-entry-*",
            &crate::secret_entry::Entries::new_label()
        ));
        assert!(crate::secret_entry::Entries::new_label().starts_with("secret-entry-"));
    }

    /// No other capability grants the entry commands or covers an entry window: the main
    /// windows (and the plugins that run in them) cannot call `submit`, `info` or `cancel`.
    #[test]
    fn no_other_capability_grants_the_entry_commands_or_covers_its_windows() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                for f in std::fs::read_dir(&p).unwrap().flatten() {
                    files.push(f.path());
                }
            } else {
                files.push(p);
            }
        }
        assert!(files.len() > 5);
        let label = "secret-entry-0000";
        for f in files {
            let name = f.file_name().unwrap().to_string_lossy().into_owned();
            let cap: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
            if name == "secret-entry.json" {
                continue;
            }
            assert!(
                strings(&cap["windows"]).iter().all(|w| !matches(w, label)),
                "{name} covers the entry window"
            );
            assert!(
                strings(&cap["permissions"])
                    .iter()
                    .all(|p| !p.starts_with(&format!("{PLUGIN}:"))),
                "{name} grants an entry command"
            );
        }
    }

    /// The handler lists the same commands the manifest (and so the build) names, and no command
    /// of this card carries a value to the main window.
    #[test]
    fn the_handler_serves_exactly_the_manifest_commands() {
        let src = include_str!("secret_entry.rs");
        let handler = src
            .split("generate_handler![")
            .nth(1)
            .and_then(|r| r.split(']').next())
            .unwrap();
        let listed: Vec<&str> = handler.split(',').map(str::trim).collect();
        assert_eq!(listed, COMMANDS);
    }

    /// A value is typed in the entry window and nowhere else: the commands of a card and of
    /// Settings take no value, the old command that did is gone, and the one command that carries
    /// one (a token the composer found, on its way INTO the window) is the only one named.
    #[test]
    fn no_command_of_the_main_window_carries_a_value_except_the_composers_hand_over() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let session =
            std::fs::read_to_string(manifest.join("../features/agent/rust/commands/session.rs"))
                .unwrap();
        let signature = |name: &str| -> String {
            let at = session.find(&format!("pub async fn {name}<")).unwrap();
            let end = session[at..].find(") -> Result").unwrap();
            session[at..at + end].to_string()
        };
        for name in ["agent_answer_secret", "agent_open_secret_entry"] {
            assert!(!signature(name).contains("value"), "{name}");
        }
        assert!(signature("agent_open_secret_entry_with_value").contains("value: String"));
        // Settings: the command that took a value is gone; the one that opens the window takes a name
        let lib = std::fs::read_to_string(manifest.join("src/lib.rs")).unwrap();
        assert!(!lib.contains("commands::plugins::secrets_set,"));
        assert!(lib.contains("commands::plugins::secrets_entry_open,"));
        let plugins = std::fs::read_to_string(manifest.join("src/commands/plugins.rs")).unwrap();
        let open = plugins.find("pub async fn secrets_entry_open").unwrap();
        let end = plugins[open..].find(") -> Result").unwrap();
        assert!(!plugins[open..open + end].contains("secret:"));
        assert!(!plugins[open..open + end].contains("value"));
        // the skills cards and form, and a feature's secret in Settings, open the window too
        let skills =
            std::fs::read_to_string(manifest.join("../features/skills/rust/commands.rs")).unwrap();
        let features = std::fs::read_to_string(manifest.join("src/commands/features.rs")).unwrap();
        let server =
            std::fs::read_to_string(manifest.join("../features/server/rust/commands.rs")).unwrap();
        let take = |src: &str, name: &str| -> String {
            let at = src.find(&format!("pub async fn {name}")).unwrap();
            let end = src[at..].find(") -> Result").unwrap();
            src[at..at + end].to_string()
        };
        for sig in [
            take(&skills, "skills_open_secret_entry"),
            take(&skills, "skills_form_secret_entry"),
            take(&skills, "skills_review_answer"),
            take(&skills, "skills_create"),
            take(&features, "feature_secret_entry_open"),
            take(&server, "server_secret_enter"),
        ] {
            assert!(!sig.contains("value") && !sig.contains("secret:"), "{sig}");
        }
        // the form's and the cards' types have no value field either
        let core =
            std::fs::read_to_string(manifest.join("../features/skills/rust/core.rs")).unwrap();
        assert!(!core.contains("pub value:") && !core.contains("SecretInput"));
    }

    fn read(rel: &str) -> String {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)).unwrap()
    }

    /// The events the opener hears are named once on each side: what Rust emits is what the web
    /// side listens for.
    #[test]
    fn the_events_are_named_the_same_in_rust_and_the_web_client() {
        let ts = read("src/lib/secrets-client.ts");
        for (constant, event) in [
            ("SECRET_ENTRY_DONE", crate::secret_entry::DONE_EVENT),
            ("SECRET_ENTRY_FAILED", crate::secret_entry::FAILED_EVENT),
        ] {
            let line = ts
                .lines()
                .find(|l| l.starts_with(&format!("export const {constant}")))
                .unwrap();
            assert_eq!(line.split('"').nth(1).unwrap(), event);
        }
    }

    /// What `info` sends is exactly the fields of the page's `EntryInfo` type (a field on one
    /// side only would be dropped or undefined on the other).
    #[test]
    fn the_info_the_window_is_sent_has_exactly_the_fields_of_its_typescript_type() {
        let ts = read("src/secret-entry/client.ts");
        let body = ts
            .split("export interface EntryInfo {")
            .nth(1)
            .and_then(|r| r.split("\n}").next())
            .unwrap();
        let mut ts_keys: Vec<String> = body
            .lines()
            .filter(|l| l.starts_with("  ") && !l.trim_start().starts_with(['/', '*']))
            .filter_map(|l| l.trim().split(':').next())
            .map(str::to_string)
            .collect();
        ts_keys.sort();
        let info = crate::secret_entry::Info {
            name: Some("X".into()),
            suggested: None,
            has_prefill: false,
            agent: false,
            folder: None,
            feature: None,
            server: None,
            server_address: None,
            replaces: false,
        };
        let mut rust_keys: Vec<String> = serde_json::to_value(&info)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        rust_keys.sort();
        assert_eq!(rust_keys, ts_keys);
        // and what the opener hears: a name and a flag
        let saved = serde_json::to_value(crate::secret_entry::Saved {
            name: "X".into(),
            replaced: false,
        })
        .unwrap();
        let mut keys: Vec<&str> = saved
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(keys, ["name", "replaced"]);
        let failed = serde_json::to_value(crate::secret_entry::Failed {
            name: "X".into(),
            message: "why".into(),
        });
        assert_eq!(
            failed.unwrap(),
            serde_json::json!({"name": "X", "message": "why"})
        );
    }
}
