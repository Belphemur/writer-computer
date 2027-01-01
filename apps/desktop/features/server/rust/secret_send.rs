//! "Send secrets…" and "Import file…" on a server's page (ADR 2026-12-31 "Export and import secrets
//! in one encrypted file", section 4): the secret-entry window sends an encrypted export and its
//! password to the paired server, which opens it itself (`control::secrets_import`). This is where
//! they go: over the persistent connection, to the address and the certificate the window was opened
//! for, or nowhere. Nothing of either touches a disk, a log or an event. The look before the yes is
//! the same command with values that are made up (`secret_entry::transfer::stand_ins`).

use super::commands::{connections_of, write_failed, Target};
use super::connection::{PersistentClient, When};
use super::control::SECRETS_IMPORT;
use crate::commands::blocking;
use crate::control::protocol::{ControlError, ControlErrorCode, SecretWire};
use crate::control::secrets_import::{SecretsImportArgs, SecretsImportReply};
use crate::error::AppError;
use crate::plugin_secrets::{Import, ImportPlan, SecretValues};
use crate::secret_confirm::{self, Confirm};
use crate::secret_entry::{Destination, Purpose, Receiver, Sealed};
use std::sync::Arc;
use tauri::Runtime;

struct PairedServer<R: Runtime> {
    app: tauri::AppHandle<R>,
    target: Target,
}

impl<R: Runtime> PairedServer<R> {
    /// The persistent connection to it. The client keeps the address and certificate of the record
    /// it is started with, and that record is judged as it is read.
    fn client(&self) -> Result<Arc<PersistentClient>, String> {
        let stored = || Ok(self.target.unchanged(&self.app)?.persistent());
        connections_of(&self.app)
            .and_then(|all| all.get_or_start(&self.app, &self.target.host.id, stored))
            .map_err(|e| e.to_string())
    }
}

/// `secrets.import` with `sealed`: what it would do, or, with the plan the person `agreed` to, the
/// write.
fn send(
    client: &PersistentClient,
    sealed: &Sealed,
    agreed: Option<&ImportPlan>,
) -> Result<SecretsImportReply, String> {
    let args = SecretsImportArgs {
        file: SecretWire::new(sealed.text()),
        password: SecretWire::new(sealed.password().expose()),
        apply: agreed.is_some(),
        agreed: agreed.map(|plan| plan.readers.clone()).unwrap_or_default(),
    };
    // a write that waited for a connection could go out long after the yes
    let when = if args.apply {
        When::Now
    } else {
        When::Connected
    };
    client
        .call_typed_when(when, "secrets.import", Some(&args), Some(SECRETS_IMPORT))
        .map_err(|e| said(e, args.apply))
}

/// Why the call failed, for the window ([`write_failed`] when it was to write).
pub(super) fn said(error: ControlError, wrote: bool) -> String {
    match error.code {
        ControlErrorCode::UnknownCommand => "Update the server first.".into(),
        _ if wrote => write_failed(error),
        _ => error.message,
    }
}

impl<R: Runtime> Destination for PairedServer<R> {
    fn preview(&self, stand_ins: SecretValues) -> Result<ImportPlan, String> {
        let client = self.client()?;
        send(&client, &Sealed::once(stand_ins)?, None).map(SecretsImportReply::into_plan)
    }

    fn confirm(&self, plan: &ImportPlan, confirm: &dyn Confirm) -> Result<(), String> {
        let (count, replaced) = (plan.stored().count(), plan.replaced.len());
        let host = &self.target.host;
        secret_confirm::send_to_server(
            confirm,
            (host.name.as_str(), host.address.as_str()),
            count,
            replaced,
        )
    }

    fn apply(
        &self,
        sealed: &Sealed,
        agreed: &ImportPlan,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Import, String> {
        let client = self.client()?;
        if !wanted() {
            return Ok(Import::Cancelled);
        }
        let reply = send(&client, sealed, Some(agreed))?;
        let done = if reply.applied {
            Import::Done
        } else {
            Import::Changed
        };
        Ok(done(reply.into_plan()))
    }
}

/// The server `id` as it is now, as the receiver of a window.
pub(super) fn receiver<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
) -> Result<Receiver, AppError> {
    let target = Target::of(app, id)?;
    Ok(Receiver {
        id: target.host.id.clone(),
        name: target.host.name.clone(),
        address: target.host.address.clone(),
        destination: Arc::new(PairedServer {
            app: app.clone(),
            target,
        }),
    })
}

async fn open<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    purpose: fn(Receiver) -> Purpose,
) -> Result<(), AppError> {
    let opener = webview.label().to_string();
    blocking(move || {
        let purpose = purpose(receiver(&app, &id)?);
        crate::commands::secret_entry::open_transfer(&app, purpose, opener)
    })
    .await
}

/// "Send secrets…": opens the secret-entry window, where the names are chosen. The main window
/// hears `secret-entry:done` when the server has them.
#[tauri::command]
pub async fn server_secrets_send_open<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    open(id, webview, app, Purpose::SendTo).await
}

/// "Import file…": the same window for a file of an export and its password.
#[tauri::command]
pub async fn server_secrets_import_open<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    open(id, webview, app, Purpose::ImportTo).await
}
