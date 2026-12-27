//! Update in place (`SPECs/server-mode-spec.md` §5.1 "Upgrade", ADR
//! 2026-12-26-guide-remote-docker-setup-...): the desktop replaces the container of a server it set
//! up with one of this app's own image, made from the run shape in the host's record, on the same
//! volumes, port and context, so the pairing stays. A server the user set up is theirs to update.
//! Whatever fails after the old container was stopped, the old image is started again.

use super::commands::{
    self, app_data, connections_of, container_step, container_stopped, docker_failure,
    docker_remove_args, docker_run, docker_run_args, docker_step_ok, docker_stop_args, has_context,
    hosts_changed, image_ready, inspect_state, io_err, normalized_context, output_is_name_conflict,
    restart_host_connection, stored_connection, when_up, AskFailed, StartPhase, StartProgress,
};
use super::control::{self, HostInfo, HOST_INFO};
use super::store::{self, HostRecord, RunShape};
use crate::commands::blocking;
use crate::control::protocol::ControlError;
use crate::error::AppError;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, Runtime};

/// What is being set up, started, stopped, updated or removed now: one of these at a time for each
/// server and for each container, which a server that is only being set up has already.
#[derive(Default)]
pub(crate) struct HostOperations(Mutex<HashSet<Subject>>);

#[derive(Clone, PartialEq, Eq, Hash)]
enum Subject {
    Host(String),
    Container {
        context: Option<String>,
        name: String,
    },
}

impl Subject {
    fn container(context: Option<&str>, name: &str) -> Self {
        Subject::Container {
            context: normalized_context(context).map(str::to_string),
            name: name.trim().to_string(),
        }
    }
}

/// Held for the length of one operation.
pub(crate) struct Operation {
    operations: Arc<HostOperations>,
    subjects: Vec<Subject>,
}

impl Drop for Operation {
    fn drop(&mut self) {
        let mut running = self.operations.0.lock();
        for subject in &self.subjects {
            running.remove(subject);
        }
    }
}

fn begin<R: Runtime>(
    app: &tauri::AppHandle<R>,
    subjects: Vec<Subject>,
) -> Result<Operation, AppError> {
    connections_of(app)?;
    let operations = Arc::clone(&app.state::<Arc<HostOperations>>());
    {
        let mut running = operations.0.lock();
        if subjects.iter().any(|s| running.contains(s)) {
            return Err(AppError::Refused(
                "This server is already being started, stopped, updated or removed".into(),
            ));
        }
        running.extend(subjects.iter().cloned());
    }
    Ok(Operation {
        operations,
        subjects,
    })
}

pub(crate) fn begin_operation<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
) -> Result<Operation, AppError> {
    let id = id.trim().to_string();
    let host = store::find(&app_data(app)?, &id).map_err(io_err)?;
    let mut subjects = vec![Subject::Host(id)];
    if let Some(host) = &host {
        if let Some(name) = host.container.as_deref().filter(|c| !c.trim().is_empty()) {
            subjects.push(Subject::container(host.context.as_deref(), name));
        }
    }
    begin(app, subjects)
}

/// [`begin_operation`] for a server that has no record yet, only its container's name.
pub(crate) fn begin_setup<R: Runtime>(
    app: &tauri::AppHandle<R>,
    context: Option<&str>,
    container: &str,
) -> Result<Operation, AppError> {
    begin(app, vec![Subject::container(context, container)])
}

/// What the row of a server says about updates.
#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    /// This desktop set the server up, so it updates it.
    pub managed: bool,
    /// This app's version, when the server runs an older one.
    pub available: Option<String>,
}

/// The container this desktop made, with how: `None` for a server the user set up.
fn managed(host: &HostRecord) -> Option<Made<'_>> {
    let named = |v: &'_ Option<String>| v.as_deref().is_some_and(|v| !v.trim().is_empty());
    let shape = host.run_shape.as_ref()?;
    (has_context(host) && named(&host.container) && named(&host.data_volume)).then(|| Made {
        shape,
        context: host.context.as_deref(),
        container: host.container.as_deref().unwrap_or_default(),
        data_volume: host.data_volume.as_deref().unwrap_or_default(),
    })
}

struct Made<'a> {
    shape: &'a RunShape,
    context: Option<&'a str>,
    container: &'a str,
    data_volume: &'a str,
}

fn this_version() -> &'static str {
    commands::build_version().trim_start_matches('v')
}

/// The release of a published image; `None` for one the user chose, whose tag says nothing.
fn release_of(image: &str) -> Option<&str> {
    image.strip_prefix(&commands::server_image_for(""))
}

/// The server's container was replaced by hand with a release this app does not know: putting this
/// app's own in its place would be a downgrade.
fn is_ahead(version: &str) -> bool {
    crate::version::is_later_release(version, this_version())
}

/// From the record alone, so a stopped server has its answer too.
pub(crate) fn update_info(host: &HostRecord) -> UpdateInfo {
    let made = managed(host);
    let ahead = host.version.as_deref().is_some_and(is_ahead);
    let runs = match &made {
        Some(made) => release_of(&made.shape.image),
        None => host.version.as_deref(),
    };
    UpdateInfo {
        managed: made.is_some(),
        available: runs
            .filter(|v| !ahead && crate::version::is_older(v, this_version()))
            .map(|_| this_version().to_string()),
    }
}

impl Made<'_> {
    /// The record is a file: what it says is checked as the setup checks what the user typed.
    fn check(&self) -> Result<(), String> {
        let shape = self.shape;
        commands::validate_container_name(self.container)?;
        commands::validate_volume_name(self.data_volume)?;
        commands::validate_image(&shape.image)?;
        let source = shape.vault_source.clone();
        let is_path = source.starts_with('/');
        let (path, volume) = if is_path {
            (Some(source), None)
        } else {
            (None, Some(source))
        };
        let (checked, _) = commands::vault_target(path, volume)?;
        if checked != shape.vault_source
            || shape.port == 0
            || shape.bind.parse::<std::net::IpAddr>().is_err()
        {
            return Err("how this server was set up cannot be read: set it up again".into());
        }
        if is_path && self.context.is_some_and(commands::context_is_local) {
            commands::check_local_vault(&checked)?;
        }
        Ok(())
    }

    fn run_args(&self, image: &str) -> Vec<String> {
        docker_run_args(
            self.container,
            self.data_volume,
            &self.shape.vault_source,
            &self.shape.bind,
            self.shape.port,
            commands::this_zone().as_deref(),
            image,
        )
    }

    /// Runs the container of `image`. `Ok(false)`: another container took the name meanwhile.
    fn run(&self, image: &str) -> Result<bool, AppError> {
        let out = docker_run(self.context, &self.run_args(image), Duration::from_secs(60))?;
        if out.ok() {
            Ok(true)
        } else if output_is_name_conflict(&out) {
            Ok(false)
        } else {
            let what = "the server container could not start";
            Err(docker_failure(what, &out))
        }
    }

    /// The container again, of the recorded image.
    fn run_again(&self) -> Result<(), AppError> {
        if self.run(&self.shape.image)? {
            return Ok(());
        }
        let taken = commands::docker_name_conflict(self.container);
        Err(AppError::Refused(taken))
    }
}

/// Starts the server's container and answers how often Docker restarted it before. One that is gone
/// (the app ended between the two containers of an update) is made again, for a server this desktop
/// set up.
pub(super) fn start_container(host: &HostRecord, container: &str) -> Result<u32, AppError> {
    let context = host.context.as_deref();
    let start = ["start".to_string(), container.to_string()];
    let out = docker_run(context, &start, Duration::from_secs(60))?;
    if out.ok() {
        let state = inspect_state(context, container);
        return Ok(state.map_or(0, |out| commands::restart_count(&out)));
    }
    let gone = docker_step_ok(&out, &["no such container"]);
    let Some(made) = managed(host).filter(|_| gone) else {
        return Err(docker_failure("the server could not be started", &out));
    };
    made.check().map_err(AppError::Refused)?;
    // an image no container uses may have been cleaned up
    image_ready(context, &made.shape.image, &|_| {})?;
    made.run_again()?;
    Ok(0)
}

/// Ask the server at its stored address, with its stored pin and token.
fn ask_host<R: Runtime>(app: &tauri::AppHandle<R>, id: &str) -> Result<HostInfo, AskFailed> {
    let (host, token, pin, device_id, device_name) =
        stored_connection(app, id).map_err(AskFailed::Refused)?;
    let info: HostInfo = control::call_typed::<HostInfo, ()>(
        &host.address,
        &pin,
        &token,
        &device_id,
        &device_name,
        HOST_INFO,
        "host.info",
        None,
    )?;
    if info.host_id != host.host_id {
        let error = ControlError::internal("another server answered at this address");
        return Err(AskFailed::Refused(commands::control_err(error)));
    }
    Ok(info)
}

/// Refuses to replace a server that works, or that is ahead of this app. A stopped one has no turn
/// to lose; one that runs must say that it has none.
fn may_replace<R: Runtime>(
    app: &tauri::AppHandle<R>,
    host: &HostRecord,
    made: &Made<'_>,
) -> Result<(), AppError> {
    let state = inspect_state(made.context, made.container)?;
    if container_stopped(&state, u32::MAX) {
        return Ok(());
    }
    let why = match ask_host(app, &host.id) {
        Ok(info) if is_ahead(&info.version) => {
            "This server runs a newer Writer than this app: update this app".to_string()
        }
        Ok(info) => match info.turn_running {
            Some(false) => return Ok(()),
            Some(true) => "An agent is working on this server: wait for it or stop it, then update",
            None => {
                "This server is too old to say whether an agent is working: stop it, then update"
            }
        }
        .to_string(),
        Err(AskFailed::Refused(e)) => cannot_tell(&e.to_string()),
        Err(AskFailed::Again(why)) => cannot_tell(&why),
    };
    Err(AppError::Refused(why))
}

fn cannot_tell(why: &str) -> String {
    format!("The server did not say whether an agent is working ({why}): stop it, then update")
}

/// Which container has the server's name while it is replaced.
#[derive(Clone, Copy, PartialEq)]
enum There {
    Old,
    None,
    New,
}

fn replace<R: Runtime>(
    app: &tauri::AppHandle<R>,
    host: &HostRecord,
    made: &Made<'_>,
    image: &str,
    at: &dyn Fn(StartPhase),
    there: &mut There,
) -> Result<HostInfo, AppError> {
    at(StartPhase::Stop);
    // stopped first, for the host's own time to close
    container_step(
        host,
        made.container,
        &docker_stop_args(made.container),
        "the server could not be stopped",
    )?;
    container_step(
        host,
        made.container,
        &docker_remove_args(made.container),
        "the old container could not be removed",
    )?;
    *there = There::None;
    at(StartPhase::Start);
    let ran = made.run(image);
    if matches!(ran, Ok(false)) {
        return Err(AppError::Refused(commands::docker_name_conflict(
            made.container,
        )));
    }
    // also a `docker run` that failed can leave its container
    *there = There::New;
    ran?;
    at(StartPhase::OpenVault);
    when_up(app, made.context, made.container, 0, || {
        ask_host(app, &host.id)
    })
}

/// The old server again, from the same run shape; there is a container when this fails only if
/// Docker could make it.
fn restore<R: Runtime>(
    app: &tauri::AppHandle<R>,
    host: &HostRecord,
    made: &Made<'_>,
    there: There,
) -> Result<(), AppError> {
    let restarts = if there == There::Old {
        start_container(host, made.container)?
    } else {
        // never a start: a new container that could not be removed still has the name
        made.run_again()?;
        0
    };
    when_up(app, made.context, made.container, restarts, || {
        ask_host(app, &host.id)
    })
    .map(|_| ())
}

/// The new container goes, with its log kept for "Show logs". Its volumes are the server's.
fn discard_new(data: &Path, made: &Made<'_>, reason: &AppError) {
    let stop = docker_stop_args(made.container);
    if let Err(e) = docker_run(made.context, &stop, Duration::from_secs(60)) {
        log::warn!(target: "server", "the new server container was not stopped: {e}");
    }
    if !commands::cleanup_failed_start(data, made.context, made.container) {
        commands::keep_failed_reason(data, made.context, made.container, &reason.to_string());
    }
}

#[tauri::command]
pub async fn server_update_info<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<UpdateInfo, AppError> {
    blocking(move || {
        let host = store::find(&app_data(&app)?, &id)
            .map_err(io_err)?
            .ok_or_else(|| AppError::NotFound("host".into()))?;
        Ok(update_info(&host))
    })
    .await
}

/// Replace the container of a server this desktop set up with one of this app's image.
#[tauri::command]
pub async fn server_update_host<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let _operation = begin_operation(&app, &id)?;
        let data = app_data(&app)?;
        let host = store::find(&data, &id)
            .map_err(io_err)?
            .ok_or_else(|| AppError::NotFound("host".into()))?;
        let at = |phase| {
            let host = Some(host.id.clone());
            let _ = app.emit_to(
                window.as_str(),
                commands::START_PROGRESS,
                StartProgress { phase, host },
            );
        };
        let made = managed(&host).ok_or_else(|| {
            AppError::Refused(format!(
                "Writer did not set up {}: update it on its machine",
                host.name
            ))
        })?;
        made.check().map_err(AppError::Refused)?;
        if update_info(&host).available.is_none() {
            return Err(AppError::Refused("There is no newer version".into()));
        }
        let image = commands::server_image_for(this_version());
        may_replace(&app, &host, &made)?;
        image_ready(made.context, &image, &at)?;
        // the download can take minutes: a turn may have started, or the feature was switched off
        may_replace(&app, &host, &made)?;
        connections_of(&app)?;

        let _ = store::set_failed_logs(&data, None);
        let mut there = There::Old;
        let outcome = match replace(&app, &host, &made, &image, &at, &mut there) {
            Ok(info) => store::update_host(&data, &host.id, |h| {
                if let Some(shape) = &mut h.run_shape {
                    shape.image = image.clone();
                }
                h.version = Some(info.version.clone());
                h.last_seen = Some(crate::features::recovery::now_ms() as f64);
            })
            .map(|_| ())
            .map_err(io_err),
            Err(reason) => {
                log::warn!(target: "server", "a server update failed: the old version is started again");
                at(StartPhase::Restore);
                if there == There::New {
                    discard_new(&data, &made, &reason);
                }
                Err(AppError::Refused(match restore(&app, &host, &made, there) {
                    Ok(()) => format!("The update failed and the old version runs again: {reason}"),
                    Err(e) => format!(
                        "The update failed: {reason}. The old version did not come back: {e}"
                    ),
                }))
            }
        };
        // the running client may be in a long pause between two tries
        restart_host_connection(&app, &host.id);
        hosts_changed(&app);
        outcome
    })
    .await
}
