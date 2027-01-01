//! `secrets.import` (`SPECs/server-mode-spec.md` §4.3, ADR 2026-12-31 "Export and import secrets in
//! one encrypted file", section 4): a paired desktop sends an encrypted export and its password, and
//! this server opens it in memory and stores what is in it for its agent, in one write.
//!
//! `apply: false` says what it would do and writes nothing. `apply: true` does it when that is still
//! what the desktop showed: [`SecretsImportArgs::agreed`] is, for each secret it said is replaced, the
//! hash of who reads it that the preview answered. A name the person was not told of, or one that
//! others read by now, refuses the whole of it and answers the new plan (`applied: false`).
//!
//! Only this channel has it: no tool, `writer` command or room imports a secret.

use super::commands::{blocking, secret_write_error, store_unavailable};
use super::protocol::SecretWire;
use crate::ipc::host::BoxFuture;
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{Adapted, Call, CommandDescriptor, Rpc, VaultRule};
use crate::plugin_secrets::{Import, ImportFor, ImportPlan};
use crate::secret_export::{self, Password};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
    /// By replaced name, the hash of who reads it.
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
            let host = ctx.host;
            let store = host.secrets().ok_or_else(store_unavailable)?;
            let password = Password::typed(args.password.expose());
            let secrets = secret_export::open(args.file.expose().as_bytes(), &password)
                .map_err(|e| IpcError::invalid_args(e.to_string()))?;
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
            // the desktop was told of a timeout by then: nothing is written behind its back
            let in_time = || began.elapsed() < TIMEOUT;
            match store
                .import_secrets(&secrets, &who, &agreed, &in_time)
                .map_err(secret_write_error)?
            {
                Import::Done(plan) => {
                    for name in plan.stored().filter(|name| waiting.contains_key(*name)) {
                        // false: its chat stopped waiting meanwhile
                        host.answer_agent_secret(name);
                    }
                    log::info!(
                        target: "control",
                        "secrets imported (added={}, replaced={}, skipped={})",
                        plan.added.len(),
                        plan.replaced.len(),
                        plan.skipped.len()
                    );
                    Ok(SecretsImportReply::of(plan, true))
                }
                Import::Changed(plan) => Ok(SecretsImportReply::of(plan, false)),
                Import::Cancelled => {
                    Err(IpcError::new(ErrorCode::Timeout, "the command timed out"))
                }
            }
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
