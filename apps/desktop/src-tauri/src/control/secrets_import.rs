//! `secrets.import` (`SPECs/server-mode-spec.md` §4.3, ADR 2026-12-31 "Export and import secrets in
//! one encrypted file", section 4): a paired desktop sends an encrypted export and its password, and
//! this server opens it in memory and stores what is in it for its agent, in one write.
//!
//! `apply: false` says what it would do and writes nothing. `apply: true` does it when that is still
//! what the desktop showed: [`SecretsImportArgs::agreed`] is, for each secret it said is replaced, the
//! hash of who reads it that the preview answered, and for each it said is added, the hash of nobody. A
//! name the person was not told of, one that others read by now, or one that is new by now, refuses the
//! whole of it and answers the new plan (`applied: false`).
//!
//! Making the key takes seconds, and the desktop can be gone by then: when its time is over, or it is
//! no longer paired, no key is made and nothing is written ([`over`]).
//!
//! Only this channel has it: no tool, `writer` command or room imports a secret.

use super::commands::{
    answer_waiting, blocking, call_data_dir, call_device_id, secret_write_error, store_unavailable,
};
use super::devices;
use super::protocol::SecretWire;
use crate::ipc::host::{BoxFuture, Host};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{Adapted, Call, CommandDescriptor, Rpc, VaultRule};
use crate::plugin_secrets::{Import, ImportFor, ImportPlan};
use crate::secret_export::{self, Password};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// Making the key takes a moment, on a small server a few seconds.
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Neither the file nor the password prints.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsImportArgs {
    /// The text of the export.
    pub file: SecretWire,
    pub password: SecretWire,
    pub apply: bool,
    /// The `readers` of the plan the person said yes to.
    #[serde(default)]
    pub agreed: BTreeMap<String, String>,
}

/// What an import does, or would do: names, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsImportReply {
    pub added: Vec<String>,
    pub replaced: Vec<String>,
    pub skipped: Vec<String>,
    /// By stored name, the hash of who reads it now.
    pub readers: BTreeMap<String, String>,
    /// It was written.
    pub applied: bool,
}

impl SecretsImportReply {
    fn of(plan: ImportPlan, applied: bool) -> Self {
        Self {
            added: plan.added,
            replaced: plan.replaced,
            skipped: plan.skipped,
            readers: plan.readers,
            applied,
        }
    }

    /// The plan it carries, for the desktop that asked.
    pub fn into_plan(self) -> ImportPlan {
        ImportPlan {
            added: self.added,
            replaced: self.replaced,
            skipped: self.skipped,
            readers: self.readers,
        }
    }
}

/// Why an import that `device` asked for at `began` must not go on, if it must not. Its session ends
/// with a timeout or a revoke, but not the work it began.
pub(super) fn over(began: Instant, data_dir: &Path, device: &str) -> Option<IpcError> {
    over_after(began, TIMEOUT, data_dir, device)
}

/// [`over`] for a command that has `limit`.
pub(super) fn over_after(
    began: Instant,
    limit: Duration,
    data_dir: &Path,
    device: &str,
) -> Option<IpcError> {
    if began.elapsed() >= limit {
        return Some(IpcError::new(ErrorCode::Timeout, "the command timed out"));
    }
    match devices::is_paired(data_dir, device) {
        Ok(true) => None,
        Ok(false) => Some(IpcError::new(ErrorCode::Unauthorized, "unauthorized")),
        Err(why) => Some(IpcError::new(ErrorCode::Internal, why)),
    }
}

/// The import itself. `over` is asked before the key is made and right before the write.
pub(super) fn import(
    host: &dyn Host,
    args: SecretsImportArgs,
    over: &dyn Fn() -> Option<IpcError>,
) -> Result<SecretsImportReply, IpcError> {
    let why = RefCell::new(None);
    let goes_on = || {
        *why.borrow_mut() = over();
        why.borrow().is_none()
    };
    let gave_up = || {
        let why = why.borrow_mut().take();
        why.unwrap_or_else(|| IpcError::new(ErrorCode::Internal, "the import was given up"))
    };
    let store = host.secrets().ok_or_else(store_unavailable)?;
    let password = Password::typed(args.password.expose());
    let secrets = secret_export::open_while(args.file.expose().as_bytes(), &password, &goes_on)
        .map_err(|e| match e {
            secret_export::Error::GivenUp => gave_up(),
            e => IpcError::invalid_args(e.to_string()),
        })?;
    let asked = host.pending_secret_names();
    let waiting: BTreeMap<String, Vec<String>> = asked
        .into_iter()
        .filter(|name| secrets.0.contains_key(name))
        .map(|name| {
            let chats = host.pending_secret_targets(&name);
            (name, chats.into_iter().filter_map(|(.., p)| p).collect())
        })
        .collect();
    let who = ImportFor::Agent { waiting: &waiting };
    if !args.apply {
        let plan = store
            .import_plan(&secrets, &who)
            .map_err(secret_write_error)?;
        return Ok(SecretsImportReply::of(plan, false));
    }
    let agreed = ImportPlan {
        readers: args.agreed,
        ..ImportPlan::default()
    };
    let plan = match store
        .import_secrets(&secrets, &who, &agreed, &goes_on)
        .map_err(secret_write_error)?
    {
        Import::Done(plan) => plan,
        Import::Changed(plan) => return Ok(SecretsImportReply::of(plan, false)),
        Import::Cancelled => return Err(gave_up()),
    };
    log::info!(
        target: "control",
        "secrets imported (added={}, replaced={}, skipped={})",
        plan.added.len(),
        plan.replaced.len(),
        plan.skipped.len()
    );
    // those that wait by now, not those of before the write
    for name in host.pending_secret_names() {
        if plan.stored().any(|stored| *stored == name)
            && answer_waiting(host, store, &name).is_err()
        {
            // the import is done; the chat goes on waiting
            log::warn!(target: "control", "a chat could not be given an imported secret");
        }
    }
    Ok(SecretsImportReply::of(plan, true))
}

pub struct SecretsImportCmd;

impl Rpc for SecretsImportCmd {
    type Args = SecretsImportArgs;
    type Reply = SecretsImportReply;

    fn name(&self) -> &'static str {
        "secrets.import"
    }

    fn call(
        &self,
        ctx: Call,
        args: SecretsImportArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let began = Instant::now();
        Box::pin(blocking(move || {
            let (data_dir, device) = (call_data_dir(&ctx)?, call_device_id(&ctx));
            import(&*ctx.host, args, &|| over(began, &data_dir, &device))
        }))
    }
}

pub(super) static SECRETS_IMPORT: Adapted<SecretsImportCmd> = Adapted::new(
    SecretsImportCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: TIMEOUT,
        feature: None,
        tools: &[],
    },
);
