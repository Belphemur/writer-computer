//! The Tauri half of the secret-entry window (`secret_entry`, ADR 2026-12-02 addendum 3, point 4):
//! the window itself and its commands: `plugin:secret-entry|info`, `submit` and `cancel`, and for
//! the encrypted file of an export (ADR 2026-12-31) `export`, `choose_file`, `preview`,
//! `preview_send` and `import`.
//!
//! They are a plugin of their own so that ONLY the capability `capabilities/secret-entry.json`
//! grants them, to windows labelled `secret-entry-*`; no main window's capability lists them. Each
//! one also checks the calling window's label against the request it was opened for. The page the
//! window loads (`secret-entry.html`) imports no plugin host (a test pins its import graph). The
//! value moves from that page to where the request sends it (the keyring, or the server it is for) in
//! `submit` and goes nowhere else; the window that asked hears `secret-entry:done` (names, never a
//! value: `DONE_EVENT`), or `secret-entry:failed` with a name and a reason when the save fails after its window was
//! cancelled.

use super::blocking;
use super::confirm::ConfirmPort;
use crate::error::AppError;
use crate::plugin_secrets::{Import, ImportPlan, PluginSecrets};
use crate::secret_entry::{
    Ctx, Entries, FileDialogs, Info, Purpose, Request, Saved, Task, DONE_EVENT, FAILED_EVENT,
    LABEL_PREFIX, PAGE,
};
use std::path::PathBuf;
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder};

const WIDTH: f64 = 460.0;

/// The window's height: a name, a value, two buttons and a few lines, or a list of names over them.
fn height(task: Task) -> f64 {
    match task {
        Task::Save => 360.0,
        Task::Export | Task::Send => 540.0,
        Task::Import => 420.0,
    }
}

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
    let (task, opener) = (request.purpose.task(), request.opener.clone());
    for stale in app.state::<Entries>().register(label.clone(), request) {
        if let Some(w) = app.get_webview_window(&stale) {
            let _ = w.destroy();
        }
    }
    build(app, label, task, &opener)
}

/// Makes the window of the request registered as `label`.
fn build<R: Runtime>(
    app: &AppHandle<R>,
    label: String,
    task: Task,
    opener: &str,
) -> Result<(), AppError> {
    let height = height(task);
    let opener = app.get_webview_window(opener);
    let entries = app.state::<Entries>();
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(PAGE.into()))
        .title("Writer secret")
        .inner_size(WIDTH, height)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .center()
        .focused(true);
    let built = match opener.as_ref() {
        Some(parent) => builder.parent(parent).and_then(|b| b.build()),
        None => builder.build(),
    };
    // a request that stayed with no window would look like one that is being opened, for good
    let window = built.map_err(|e| {
        entries.cancel(&label);
        AppError::Io(e.to_string())
    })?;
    // closing the window by any means is a cancel (`Entries::cancel`)
    let handle = app.clone();
    let closing = label.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            handle.state::<Entries>().cancel(&closing);
        }
    });
    // another request of the opener took its place while it was made, and found no window to close
    if !entries.is_open(&label) {
        let _ = window.destroy();
    }
    Ok(())
}

/// Opens the window for an export, an import or a send (`purpose`) that `opener` asks for. One it has
/// open already, for whatever it was opened, is shown again with what was typed in it, never
/// replaced: the opener also runs community plugins, which could ask too. So is one that another
/// window opened for the same server, and both hear how it ends. One that is being opened comes.
pub fn open_transfer<R: Runtime>(
    app: &AppHandle<R>,
    purpose: Purpose,
    opener: String,
) -> Result<(), AppError> {
    let (label, task) = (Entries::new_label(), purpose.task());
    let request = Request::transfer(purpose, opener.clone());
    let Some(label) = app.state::<Entries>().open_for(label.clone(), request) else {
        return build(app, label, task, &opener);
    };
    match app.get_webview_window(&label) {
        Some(window) => window.set_focus().map_err(|e| AppError::Io(e.to_string())),
        None => Ok(()),
    }
}

/// Runs `work` with what the window's work needs from the app. Blocking, because a native
/// dialog waits for the person.
async fn with_ctx<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    work: impl FnOnce(&Entries, &Ctx<'_>) -> Result<T, String> + Send + 'static,
) -> Result<T, AppError> {
    let consumers = crate::features::live_secret_consumers(&app);
    blocking(move || {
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
        work(&app.state::<Entries>(), &ctx).map_err(refused)
    })
    .await
}

/// Closes the window `label`: what it was opened for is done.
fn close<R: Runtime>(app: &AppHandle<R>, label: &str) {
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.destroy();
    }
}

/// The system's file dialogs over the window `label`.
struct NativeFiles<R: Runtime> {
    app: AppHandle<R>,
    label: String,
}

impl<R: Runtime> NativeFiles<R> {
    fn dialog(&self) -> FileDialogBuilder<R> {
        let dialog = self.app.dialog().file();
        match self.app.get_webview_window(&self.label) {
            Some(window) => dialog.set_parent(&window),
            None => dialog,
        }
    }
}

impl<R: Runtime> FileDialogs for NativeFiles<R> {
    fn save_as(&self, suggested: &str) -> Option<PathBuf> {
        let dialog = self.dialog().set_file_name(suggested);
        dialog.blocking_save_file()?.into_path().ok()
    }

    // no filter by extension: a file renamed on its way still opens, and another kind is refused
    // by its first line
    fn choose(&self) -> Option<PathBuf> {
        self.dialog().blocking_pick_file()?.into_path().ok()
    }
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
    let closing = label.clone();
    let saved = with_ctx(app.clone(), move |entries, ctx| {
        entries.submit(&label, name, value, ctx)
    })
    .await?;
    log::info!(
        "secret entry: stored a secret (replaced={})",
        saved.replaced
    );
    close(&app, &closing);
    Ok(())
}

/// Writes the chosen secrets to an encrypted file, where the person says. `false`: they cancelled
/// that dialog, and the window stays as it is. It closes when the file is written.
#[tauri::command]
async fn export<R: Runtime>(
    names: Vec<String>,
    password: String,
    repeated: String,
    webview: tauri::Webview<R>,
    app: AppHandle<R>,
) -> Result<bool, AppError> {
    let label = webview.label().to_string();
    let files = NativeFiles {
        app: app.clone(),
        label: label.clone(),
    };
    let exported = with_ctx(app.clone(), move |entries, ctx| {
        entries.export(&files.label, &names, (&password, &repeated), &files, ctx)
    })
    .await?;
    let Some(count) = exported else {
        return Ok(false);
    };
    log::info!("secret entry: exported secrets (count={count})");
    close(&app, &label);
    Ok(true)
}

/// Asks for the file of an import. The page gets its name, or `null` when the dialog was cancelled.
#[tauri::command]
async fn choose_file<R: Runtime>(
    webview: tauri::Webview<R>,
    app: AppHandle<R>,
) -> Result<Option<String>, AppError> {
    let files = NativeFiles {
        app: app.clone(),
        label: webview.label().to_string(),
    };
    blocking(move || {
        app.state::<Entries>()
            .choose_file(&files.label, &files)
            .map_err(refused)
    })
    .await
}

/// What importing the chosen file would do: names, never a value. Writes nothing.
#[tauri::command]
async fn preview<R: Runtime>(
    password: String,
    webview: tauri::Webview<R>,
    app: AppHandle<R>,
) -> Result<ImportPlan, AppError> {
    let label = webview.label().to_string();
    with_ctx(app, move |entries, ctx| {
        entries.preview(&label, &password, ctx)
    })
    .await
}

/// What sending the chosen secrets to the window's server would do there: names, never a value.
/// Writes nothing.
#[tauri::command]
async fn preview_send<R: Runtime>(
    names: Vec<String>,
    webview: tauri::Webview<R>,
    app: AppHandle<R>,
) -> Result<ImportPlan, AppError> {
    let label = webview.label().to_string();
    with_ctx(app, move |entries, ctx| {
        entries.preview_send(&label, names, ctx)
    })
    .await
}

/// Imports what the preview showed, after the native confirmation when it needs one. The
/// window closes, and those that asked read their secrets again. A plan in the answer: the secrets
/// changed since, nothing was written, and this is what the page has to show now.
#[tauri::command]
async fn import<R: Runtime>(
    webview: tauri::Webview<R>,
    app: AppHandle<R>,
) -> Result<Option<ImportPlan>, AppError> {
    let label = webview.label().to_string();
    let closing = label.clone();
    let imported = with_ctx(app.clone(), move |entries, ctx| entries.import(&label, ctx)).await?;
    match imported {
        (Import::Done(plan), openers) => {
            log::info!(
                "secret entry: imported secrets (added={}, replaced={}, skipped={})",
                plan.added.len(),
                plan.replaced.len(),
                plan.skipped.len()
            );
            for opener in openers {
                let _ = app.emit_to(opener.as_str(), DONE_EVENT, &plan);
            }
            close(&app, &closing);
            Ok(None)
        }
        (Import::Changed(plan), _) => Ok(Some(plan)),
        (Import::Cancelled, _) => Ok(None),
    }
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
        .invoke_handler(tauri::generate_handler![
            info,
            submit,
            cancel,
            export,
            choose_file,
            preview,
            preview_send,
            import
        ])
        .setup(|app, _| {
            app.manage(Entries::default());
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::super::secret_entry_manifest::{COMMANDS, PLUGIN};
    use super::{open, open_transfer, Entries, Purpose, Request, Task};
    use crate::plugin_secrets::ImportPlan;
    use serde_json::Value;
    use std::path::Path;

    /// An app of the mock runtime with the windows' state, and how many windows it has.
    fn app() -> tauri::App<tauri::test::MockRuntime> {
        use tauri::Manager;
        let app = tauri::test::mock_app();
        app.manage(Entries::default());
        app
    }

    fn windows(app: &tauri::App<tauri::test::MockRuntime>) -> usize {
        use tauri::Manager;
        app.webview_windows().len()
    }

    /// A second click while the first one's window is still being made: it comes, and no other.
    #[test]
    fn a_window_that_is_being_opened_is_not_opened_twice() {
        use tauri::Manager;
        let app = app();
        let first = Request::transfer(Purpose::Export, "main".into());
        app.state::<Entries>()
            .register("secret-entry-a".into(), first);
        for purpose in [Purpose::Export, Purpose::Import] {
            open_transfer(app.handle(), purpose, "main".into()).unwrap();
        }
        assert_eq!(windows(&app), 0);
        assert!(app.state::<Entries>().is_open("secret-entry-a"));
        // another window's click is its own
        open_transfer(app.handle(), Purpose::Export, "w-2".into()).unwrap();
        assert_eq!(windows(&app), 1);
    }

    /// Its request is over by the time the window is there (another one of the opener took its place):
    /// nobody else knows of it, so it closes itself.
    #[test]
    fn a_window_whose_request_ended_while_it_was_made_does_not_stay() {
        use tauri::Manager;
        let app = app();
        let made = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = made.clone();
        app.handle()
            .plugin(
                tauri::plugin::Builder::<_, ()>::new("ends-it")
                    .on_webview_ready(move |webview| {
                        seen.store(true, std::sync::atomic::Ordering::SeqCst);
                        webview.state::<Entries>().cancel(webview.label());
                    })
                    .build(),
            )
            .unwrap();
        // the app ends with its last window, and this is the only one
        let mut passes = 0;
        app.run_return(move |app, event| match event {
            tauri::RunEvent::Ready => {
                open_transfer(app, Purpose::Export, "main".into()).unwrap();
            }
            tauri::RunEvent::MainEventsCleared => {
                passes += 1;
                assert!(passes < 5, "the window stayed");
            }
            _ => {}
        });
        assert!(made.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// A plugin in the opener can ask for an export or an import too: a form the person has open
    /// stays, with what they typed.
    #[test]
    fn an_export_or_an_import_never_takes_the_place_of_an_open_form() {
        use tauri::Manager;
        let app = app();
        let mut value = Request::transfer(Purpose::Settings, "main".into());
        value.name = Some("JIRA_TOKEN".into());
        open(app.handle(), value).unwrap();
        let label = app.webview_windows().into_keys().next().unwrap();
        for purpose in [Purpose::Export, Purpose::Import] {
            open_transfer(app.handle(), purpose, "main".into()).unwrap();
        }
        assert_eq!(windows(&app), 1);
        assert!(app.webview_windows().contains_key(&label));
        assert!(app.state::<Entries>().is_open(&label));
    }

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
    /// own commands and nothing from core, the dialog, the store or the clipboard.
    #[test]
    fn the_entry_window_has_its_own_capability_with_only_the_commands_it_needs() {
        let cap = capability("secret-entry.json");
        assert_eq!(strings(&cap["windows"]), ["secret-entry-*"]);
        let mut want: Vec<String> = COMMANDS
            .iter()
            .map(|c| format!("{PLUGIN}:allow-{}", c.replace('_', "-")))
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
        assert_eq!(
            COMMANDS,
            [
                "info",
                "submit",
                "cancel",
                "export",
                "choose_file",
                "preview",
                "preview_send",
                "import"
            ]
        );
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
        // the two that open it for an export and an import take nothing at all: no name, no path,
        // no password
        for name in ["secrets_export_open", "secrets_import_open"] {
            let at = plugins.find(&format!("pub async fn {name}")).unwrap();
            let end = plugins[at..].find(") -> Result").unwrap();
            let arguments: Vec<&str> = plugins[at..at + end]
                .lines()
                .skip(1)
                .map(str::trim)
                .collect();
            assert_eq!(
                arguments,
                ["webview: tauri::Webview,", "app: tauri::AppHandle,"]
            );
        }
        // the two that open it for a server take which server
        let send = std::fs::read_to_string(manifest.join("../features/server/rust/secret_send.rs"))
            .unwrap();
        for name in ["server_secrets_send_open", "server_secrets_import_open"] {
            let at = send.find(&format!("pub async fn {name}<")).unwrap();
            let end = send[at..].find(") -> Result").unwrap();
            let arguments: Vec<&str> = send[at..at + end].lines().skip(1).map(str::trim).collect();
            assert_eq!(
                arguments,
                [
                    "id: String,",
                    "webview: tauri::Webview<R>,",
                    "app: tauri::AppHandle<R>,"
                ]
            );
        }
        // those of a server's MCP servers take the names of things, and answer none of their values
        let setup =
            std::fs::read_to_string(manifest.join("../features/server/rust/mcp_setup.rs")).unwrap();
        for command in setup.split("#[tauri::command]").skip(1) {
            let signature = &command[..command.find(" {\n").unwrap()];
            assert!(!signature.contains("value"), "{signature}");
        }
        let shown =
            &setup[setup.find("pub struct McpAsk").unwrap()..setup.find("struct Key").unwrap()];
        assert!(!shown.contains("value:") && !shown.contains("args"));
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
        let ts_keys = |interface: &str| -> Vec<String> {
            let body = ts
                .split(&format!("export interface {interface} {{"))
                .nth(1)
                .and_then(|r| r.split("\n}").next())
                .unwrap();
            let mut keys: Vec<String> = body
                .lines()
                .filter(|l| l.starts_with("  ") && !l.trim_start().starts_with(['/', '*']))
                .filter_map(|l| l.trim().split(':').next())
                .map(str::to_string)
                .collect();
            keys.sort();
            keys
        };
        let keys_of = |value: Value| -> Vec<String> {
            let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        let info = crate::secret_entry::Info {
            task: Task::Save,
            names: Vec::new(),
            ticked: Vec::new(),
            name: Some("X".into()),
            suggested: None,
            has_prefill: false,
            agent: false,
            folder: None,
            feature: None,
            server: None,
            server_address: None,
            held: false,
            note: None,
            replaces: false,
        };
        assert_eq!(
            keys_of(serde_json::to_value(&info).unwrap()),
            ts_keys("EntryInfo")
        );
        // what an import does: names, and nothing of who may read them
        let plan = serde_json::to_value(ImportPlan::default()).unwrap();
        assert_eq!(keys_of(plan), ts_keys("ImportPlan"));
        // the tasks, which pick the page's form
        let shared = read("src/lib/secrets-client.ts");
        let tasks = shared
            .lines()
            .find_map(|l| l.strip_prefix("export type SecretEntryTask = "));
        let rust = [Task::Save, Task::Export, Task::Import, Task::Send]
            .map(|task| serde_json::to_string(&task).unwrap());
        assert_eq!(tasks.unwrap(), format!("{};", rust.join(" | ")));
        // and what the opener hears of a saved value: a name and a flag
        let saved = serde_json::to_value(crate::secret_entry::Saved {
            name: "X".into(),
            replaced: false,
        })
        .unwrap();
        assert_eq!(keys_of(saved), ["name", "replaced"]);
        let failed = serde_json::to_value(crate::secret_entry::Failed {
            task: Task::Import,
            name: None,
            message: "why".into(),
        });
        assert_eq!(
            failed.unwrap(),
            serde_json::json!({"task": "import", "name": null, "message": "why"})
        );
    }
}
