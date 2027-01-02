//! Update in place (`SPECs/server-mode-spec.md` §5.1 "Upgrade", ADR
//! 2026-12-26-guide-remote-docker-setup-...): the desktop replaces the container of a server it set
//! up with one of this app's own image, made from the run shape in the host's record, on the same
//! volumes, port and context and with the same setup label, so the pairing and the record stay. A
//! server the user set up is theirs to update. Whatever fails after the old container was stopped,
//! the old image is started again. A Stop ends an update as it ends a start, except between the two
//! containers: it leaves the old one or the new one.

use super::commands::{
    self, app_data, connections_of, container_step, container_stopped, docker_failure,
    docker_remove_args, docker_step_ok, docker_stop_args, has_context, image_ready, inspect_state,
    io_err, is_not_anothers, keep_failed_reason, output_is_name_conflict, restart_host_connection,
    stored_connection, stored_host, AskFailed, ContainerRun, Docker, Made, Start, StartPhase,
    CLEAN_UP, LOOK, NO_CONTAINER, NO_VOLUME, STEP,
};
use super::connections::Operation;
use super::control::{self, HostInfo, HOST_INFO};
use super::store::{self, HostRecord, RunShape};
use crate::commands::blocking;
use crate::control::protocol::ControlError;
use crate::error::AppError;
use serde::Serialize;
use std::path::Path;
use std::time::Duration;
use tauri::Runtime;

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
fn managed(host: &HostRecord) -> Option<Recipe<'_>> {
    let named = |v: &'_ Option<String>| v.as_deref().is_some_and(|v| !v.trim().is_empty());
    let shape = host.run_shape.as_ref()?;
    (has_context(host) && named(&host.data_volume) && named(&host.setup)).then_some(())?;
    Some(Recipe {
        host,
        shape,
        container: host.container_name()?,
        data_volume: host.data_volume.as_deref()?,
        setup: host.setup.as_deref()?,
    })
}

/// How the container of `host` is made again.
struct Recipe<'a> {
    host: &'a HostRecord,
    shape: &'a RunShape,
    container: &'a str,
    data_volume: &'a str,
    /// The id its containers are labelled with, every one of them: by it the record knows its own.
    setup: &'a str,
}

fn this_version() -> &'static str {
    crate::version::build_version()
}

/// What [`release_of`] answers for a dev image tag (`:dev`, `:dev-<sha>`): its tag names the
/// build's commit, not a release, so the running server's own version is compared instead.
pub(super) const DEV_IMAGE: &str = "dev";

/// The release of a published image; `None` for one the user chose, whose tag says nothing.
/// A dev tag answers [`DEV_IMAGE`].
pub(super) fn release_of(image: &str) -> Option<&str> {
    let tag = image
        .strip_prefix(commands::SERVER_IMAGE_PREFIX)?
        .strip_prefix(':')?;
    Some(if tag == DEV_IMAGE || tag.starts_with("dev-") {
        DEV_IMAGE
    } else {
        tag
    })
}

/// The server's container was replaced by hand with a release this app does not know: putting this
/// app's own in its place would be a downgrade.
fn is_ahead(version: &str) -> bool {
    crate::version::is_later_release(version, this_version())
}

/// Whether the new container's answer is this app's build: a `:dev` tag names a commit, so the
/// server may answer a newer build than this app's after a default-branch bump (never an older
/// one); a release tag must name this app's release.
pub(super) fn answered_is_ours(image: &str, answered: &str, this: &str) -> bool {
    if release_of(image) == Some(DEV_IMAGE) {
        crate::version::compare(answered, this)
            .is_some_and(|order| order != std::cmp::Ordering::Less)
    } else {
        crate::version::is_same_release(answered, this)
    }
}

/// From the record alone, so a stopped server has its answer too.
pub(crate) fn update_info(host: &HostRecord) -> UpdateInfo {
    let recipe = managed(host);
    let ahead = host.version.as_deref().is_some_and(is_ahead);
    let runs = match &recipe {
        // A dev tag names a commit, not a release: the server says which build it runs.
        Some(recipe) => match release_of(&recipe.shape.image) {
            Some(DEV_IMAGE) => host.version.as_deref(),
            release => release,
        },
        None => host.version.as_deref(),
    };
    UpdateInfo {
        managed: recipe.is_some(),
        available: runs
            .filter(|v| !ahead && crate::version::is_older(v, this_version()))
            .map(|_| this_version().to_string()),
    }
}

impl Recipe<'_> {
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
        let source = shape.secrets_source.clone();
        let secrets = commands::secrets_target(source, &checked, self.data_volume)?;
        if let Some(key) = &shape.git_key {
            commands::check_git_key(key, &checked)?;
        }
        if checked != shape.vault_source
            || secrets != shape.secrets_source
            || shape.port == 0
            || shape.bind.parse::<std::net::IpAddr>().is_err()
        {
            return Err("how this server was set up cannot be read: set it up again".into());
        }
        if is_path
            && self
                .host
                .context
                .as_deref()
                .is_some_and(commands::context_is_local)
        {
            commands::check_local_vault(&checked)?;
        }
        Ok(())
    }

    /// Runs the container of `image`. Never cut by a Stop: until it answers there may be no
    /// container at all.
    fn run(&self, image: &str) -> Result<(), RunFailed> {
        let zone = commands::this_zone();
        let server = ContainerRun {
            container: self.container,
            setup: self.setup,
            data_volume: self.data_volume,
            shape: self.shape,
            image,
            zone: zone.as_deref(),
        };
        let out = Docker::of(self.host)
            .run_server(&server, STEP)
            .map_err(|why| RunFailed {
                why,
                made: Made::Cut,
            })?;
        if out.ok() {
            return Ok(());
        }
        let why = if output_is_name_conflict(&out) {
            AppError::Refused(commands::docker_name_conflict(self.container))
        } else {
            docker_failure("the server container could not start", &out)
        };
        Err(RunFailed {
            why,
            made: Made::Answered,
        })
    }

    /// The container again, of the recorded image.
    fn run_again(&self) -> Result<(), AppError> {
        self.run(&self.shape.image).map_err(|failed| failed.why)
    }

    /// Refuses to make a container that is gone unless it can only be that the app ended between the
    /// two containers of an update. The record names a context, which can point at another machine or
    /// another engine by now: there the server's data is not, or its server still answers.
    fn may_make_again<R: Runtime>(&self, start: &Start<'_, R>) -> Result<(), AppError> {
        let args = ["volume", "inspect", self.data_volume].map(String::from);
        let volume = start.docker.run(&args, LOOK)?;
        if !volume.ok() {
            return Err(if docker_step_ok(&volume, NO_VOLUME) {
                AppError::Refused(
                    "This server's data is not on this Docker machine. Nothing was started.".into(),
                )
            } else {
                docker_failure("Docker did not answer", &volume)
            });
        }
        let (app, id) = (start.app.clone(), self.host.id.clone());
        let why = match start.ask(move || ask_host(&app, &id)) {
            Err(AskFailed::Again(_)) => return Ok(()),
            Ok(_) | Err(AskFailed::Answered(_)) => "This server still runs, but not where its Docker context points now. Nothing was started.".to_string(),
            Err(AskFailed::Refused(e)) => {
                format!("Writer cannot tell whether this server still runs ({e}). Nothing was started.")
            }
        };
        Err(AppError::Refused(why))
    }
}

/// Why a `docker run` did not work, and whether it may still leave a container.
struct RunFailed {
    why: AppError,
    made: Made,
}

/// Starts the server's container and answers how often Docker restarted it before. One that is gone
/// (the app ended between the two containers of an update) is made again, for a server this desktop
/// set up.
pub(super) fn start_container<R: Runtime>(
    start: &Start<'_, R>,
    host: &HostRecord,
) -> Result<u32, AppError> {
    let docker = &start.docker;
    start_or_make(docker, start.container, host, |recipe| {
        recipe.check().map_err(AppError::Refused)?;
        recipe.may_make_again(start)?;
        // an image no container uses may have been cleaned up
        image_ready(start, docker, &recipe.shape.image, false)
    })
}

/// [`start_container`]; `may_make` is asked before a container that is gone is made.
fn start_or_make(
    docker: &Docker,
    container: &str,
    host: &HostRecord,
    may_make: impl FnOnce(&Recipe<'_>) -> Result<(), AppError>,
) -> Result<u32, AppError> {
    let args = ["start".to_string(), container.to_string()];
    let out = docker.run(&args, STEP)?;
    if out.ok() {
        let state = inspect_state(docker, container);
        return Ok(state.map_or(0, |out| commands::restart_count(&out)));
    }
    let gone = docker_step_ok(&out, NO_CONTAINER);
    let Some(recipe) = managed(host).filter(|_| gone) else {
        return Err(commands::not_in_guessed_context(host, container, &out)
            .unwrap_or_else(|| docker_failure("the server could not be started", &out)));
    };
    may_make(&recipe)?;
    recipe.run_again()?;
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

/// Tells the new server that it stays: it may remove what only the version before needs. Asked for
/// once the record names the new version, after which nothing goes back. A server that did not hear it
/// removes that by itself a day later.
fn accept<R: Runtime>(app: &tauri::AppHandle<R>, id: &str) {
    let said = stored_connection(app, id).and_then(|(host, token, pin, device_id, device_name)| {
        control::call_typed::<serde_json::Value, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            control::SHORT,
            "host.accept",
            None,
        )
        .map_err(commands::control_err)
    });
    if let Err(e) = said {
        log::warn!(target: "server", "the updated server was not told that it stays: {e}");
    }
}

/// The longest an update runs on with no Stop to cut it: the old container is looked at and stopped,
/// looked at and removed, and the new one run ([`Update::replace`]); when that fails too, it is
/// cleaned up and the old one run again ([`Update::roll_back`], whose other way is shorter).
pub(super) const UNCUT: Duration = LOOK
    .saturating_add(STEP)
    .saturating_mul(2)
    .saturating_add(STEP)
    .saturating_add(CLEAN_UP)
    .saturating_add(STEP);

/// One update that runs.
struct Update<'a, R: Runtime> {
    start: &'a Start<'a, R>,
    recipe: &'a Recipe<'a>,
    data: &'a Path,
}

impl<R: Runtime> Update<'_, R> {
    fn asks(&self) -> impl Fn() -> Result<HostInfo, AskFailed> + Send + Sync + 'static {
        let (app, id) = (self.start.app.clone(), self.recipe.host.id.clone());
        move || ask_host(&app, &id)
    }

    /// The user stopped it, or the feature was switched off.
    fn is_over(&self) -> bool {
        self.start.only.stop.is_stopped() || connections_of(self.start.app).is_err()
    }

    /// Refuses to replace another server's container, a server that works, or one that is ahead of
    /// this app. A stopped one has no turn to lose; one that runs must say that it has none; one that
    /// is gone must be gone for good ([`Recipe::may_make_again`]).
    fn may_replace(&self) -> Result<(), AppError> {
        is_not_anothers(&self.start.docker, self.recipe.host)?;
        let state = inspect_state(&self.start.docker, self.recipe.container)?;
        if !state.ok() && docker_step_ok(&state, NO_CONTAINER) {
            return self.recipe.may_make_again(self.start);
        }
        if container_stopped(&state, u32::MAX) {
            return Ok(());
        }
        let why = match self.start.ask(self.asks()) {
            Ok(info) if is_ahead(&info.version) => {
                "This server runs a newer Writer than this app: update this app".to_string()
            }
            Ok(info) => match info.turn_running {
                Some(false) => return Ok(()),
                Some(true) => {
                    "An agent is working on this server: wait for it or stop it, then update"
                }
                None => {
                    "This server is too old to say whether an agent is working: stop it, then update"
                }
            }
            .to_string(),
            Err(AskFailed::Refused(e)) => cannot_tell(&e.to_string()),
            Err(AskFailed::Answered(e)) => cannot_tell(&e.to_string()),
            Err(AskFailed::Again(why)) => cannot_tell(&why),
        };
        Err(AppError::Refused(why))
    }

    /// The new container in the place of the old one. A Stop that comes meanwhile waits for it.
    fn replace(&self, image: &str) -> Result<(), Failed> {
        let Recipe {
            host, container, ..
        } = *self.recipe;
        let kept = |why| Failed {
            why,
            left: Left::Old,
        };
        self.start.progress.at(StartPhase::Stop);
        // stopped first, for the host's own time to close
        for (args, failed) in [
            (
                docker_stop_args(container),
                "the server could not be stopped",
            ),
            (
                docker_remove_args(container),
                "the old container could not be removed",
            ),
        ] {
            container_step(host, container, &args, failed).map_err(kept)?;
        }
        self.start.progress.at(StartPhase::Start);
        self.recipe.run(image).map_err(|failed| Failed {
            why: failed.why,
            left: Left::New(failed.made),
        })
    }

    /// The server of the new container, which says this app's release: another one is an old server
    /// that still answers at the address. `None` when the update is over while it waits for it. The new
    /// container then stays: it is the server's, and the record names the version before until one
    /// answers, so the next update tries again.
    fn run(&self, image: &str) -> Result<Option<HostInfo>, Failed> {
        self.replace(image)?;
        let why = match self.start.wait(StartPhase::OpenVault, 0, self.asks()) {
            Ok(info) if answered_is_ours(image, &info.version, this_version()) => {
                return Ok(Some(info))
            }
            Ok(info) => AppError::Refused(format!(
                "the server that answers still says version {}",
                info.version
            )),
            Err(_) if self.is_over() => return Ok(None),
            Err(why) => why,
        };
        Err(Failed {
            why,
            left: Left::New(Made::Answered),
        })
    }

    /// The old server again, from the same run shape. What the user is told; `None` when a Stop ended
    /// the wait for a server that is there again.
    fn roll_back(&self, failed: Failed, image: &str) -> Option<AppError> {
        let Failed { why, left } = failed;
        // The mutable `:dev` tag names a build, not a release: when the old container was replaced
        // and the pull moved that tag, restarting the recorded image is not the old version. A
        // pinned `:dev-<sha>` tag did not move, and an old container that was never replaced keeps
        // its image.
        let mutated_dev_tag = matches!(&left, Left::New(_))
            && self.recipe.shape.image == image
            && release_of(image) == Some(DEV_IMAGE)
            && image.ends_with(":dev");
        if mutated_dev_tag {
            log::warn!(
                target: "server",
                "a server update failed: starting the recorded image again"
            );
        } else {
            log::warn!(target: "server", "a server update failed: the old version is started again");
        }
        let progress = &self.start.progress;
        progress.at(StartPhase::Restore);
        let there = match left {
            Left::Old => {
                let docker = Docker::of(self.recipe.host);
                // it may be why the old one was not stopped
                is_not_anothers(&docker, self.recipe.host).and_then(|()| {
                    let Recipe {
                        host, container, ..
                    } = *self.recipe;
                    // one that is gone was removed just now: it, its image and its data were here
                    start_or_make(&docker, container, host, |_| Ok(()))
                })
            }
            Left::New(made) => {
                let setup = self.recipe.setup;
                self.start
                    .clean_up(self.data, setup, &why, made, keep_failed_reason);
                // never a start: a new container that could not be removed still has the name
                self.recipe.run_again().map(|()| 0)
            }
        };
        let back = there.and_then(|restarts| {
            match self.start.wait(StartPhase::Restore, restarts, self.asks()) {
                Err(_) if self.is_over() => Ok(None),
                other => other.map(Some),
            }
        });
        Some(AppError::Refused(match back {
            Ok(None) => return None,
            Ok(Some(_)) if mutated_dev_tag => format!(
                "The update failed and the server was started again from the updated `:dev` tag (not the old build): {why}"
            ),
            Ok(Some(_)) => format!("The update failed and the old version runs again: {why}"),
            Err(e) if mutated_dev_tag => format!(
                "The update failed: {why}. Starting the server from the updated `:dev` tag failed: {e}"
            ),
            Err(e) => {
                format!("The update failed: {why}. The old version did not come back: {e}")
            }
        }))
    }
}

fn cannot_tell(why: &str) -> String {
    format!("The server did not say whether an agent is working ({why}): stop it, then update")
}

/// Why the old container was not replaced, and which one may have its name.
struct Failed {
    why: AppError,
    left: Left,
}

enum Left {
    Old,
    /// The new one, or none: also a `docker run` that failed can leave its container.
    New(Made),
}

/// Start the stored host's container ([`start_container`]) and wait until its server answers. A
/// failed start leaves the container: it is the user's, with its logs. `None`: the user stopped it
/// meanwhile.
#[tauri::command]
pub async fn server_start_host<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<HostRecord>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let data = app_data(&app)?;
        let host = stored_host(&data, &id)?;
        let container = host.container_name().ok_or_else(|| {
            AppError::Refused("Writer did not set up this server: start it on its machine".into())
        })?;
        let context = host.context.as_deref();
        let start = Start::begin(
            &app,
            &window,
            Operation::Start,
            context,
            container,
            Some(&host),
        )?;
        // as it is now that nothing else changes it: an update may just have ended
        let host = stored_host(&data, &id)?;
        let up = start_stored(&start, &host);
        let done = start.end(up.map(|()| host.clone()))?;
        if done.is_some() {
            // it runs: an update that failed before is history
            let _ = store::set_failed_logs(&data, None);
            // the running client may be in a long pause between two tries
            restart_host_connection(&app, &id);
        }
        Ok(done)
    })
    .await
}

/// The container is started, until the server answers.
fn start_stored<R: Runtime>(start: &Start<'_, R>, host: &HostRecord) -> Result<(), AppError> {
    is_not_anothers(&start.docker, host)?;
    start.progress.at(StartPhase::Start);
    let restarts = start_container(start, host)?;
    let (app, id) = (start.app.clone(), host.id.clone());
    start.wait(StartPhase::OpenVault, restarts, move || {
        let (host, token, pin, device_id, device_name) =
            stored_connection(&app, &id).map_err(AskFailed::Refused)?;
        // any answer will do
        control::call_typed::<serde_json::Value, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            HOST_INFO,
            "host.info",
            None,
        )
        .map(|_| ())
        .map_err(AskFailed::from)
    })
}

#[tauri::command]
pub async fn server_update_info<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<UpdateInfo, AppError> {
    blocking(move || Ok(update_info(&stored_host(&app_data(&app)?, &id)?))).await
}

/// Replace the container of a server this desktop set up with one of this app's image. `None`: the
/// user stopped it meanwhile; the server has its old container or its new one.
#[tauri::command]
pub async fn server_update_host<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<HostRecord>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let data = app_data(&app)?;
        let host = stored_host(&data, &id)?;
        let not_ours = || {
            AppError::Refused(format!(
                "Writer did not set up {}: update it on its machine",
                host.name
            ))
        };
        let container = managed(&host).ok_or_else(not_ours)?.container;
        let context = host.context.as_deref();
        let start = Start::begin(
            &app,
            &window,
            Operation::Update,
            context,
            container,
            Some(&host),
        )?;
        // as it is now that nothing else changes it
        let host = stored_host(&data, &id)?;
        let recipe = managed(&host).ok_or_else(not_ours)?;
        recipe.check().map_err(AppError::Refused)?;
        if update_info(&host).available.is_none() {
            return Err(AppError::Refused("There is no newer version".into()));
        }
        let update = Update {
            start: &start,
            recipe: &recipe,
            data: &data,
        };
        let image = commands::default_server_image();
        let ready = || {
            update.may_replace()?;
            // a dev tag is mutable: the update pulls it again even when it is cached
            image_ready(
                &start,
                &start.docker,
                &image,
                release_of(&image) == Some(DEV_IMAGE),
            )?;
            // the download can take minutes: a turn may have started, or the name changed hands
            update.may_replace()?;
            connections_of(&app).map(|_| ())
        };
        if let Err(e) = ready() {
            return start.end(Err(e));
        }
        if update.is_over() {
            return Ok(None);
        }

        let _ = store::set_failed_logs(&data, None);
        let outcome = match update.run(&image) {
            Ok(None) => Ok(None),
            Ok(Some(info)) => store::update_host(&data, &host.id, |h| {
                if let Some(shape) = &mut h.run_shape {
                    shape.image = image.clone();
                }
                h.version = Some(info.version.clone());
                h.last_seen = Some(crate::features::recovery::now_ms() as f64);
            })
            .map_err(io_err)
            .inspect(|_| accept(&app, &host.id))
            .map(|host| host.filter(|_| start.only.stop.keep())),
            Err(failed) => update.roll_back(failed, &image).map_or(Ok(None), Err),
        };
        // the running client may be in a long pause between two tries
        restart_host_connection(&app, &host.id);
        outcome
    })
    .await
}
