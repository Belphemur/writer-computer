//! Export and import in the secret-entry window (ADR 2026-12-31 "Export and import secrets in one
//! encrypted file"). The format is `secret_export`; this is what the window does with it: which
//! names go into a file, where the person saves it, what a file would do to a store, and the one
//! write after their yes. A path stays in Rust, and the page gets a file's name only.
//!
//! An import goes to a [`Destination`], which gets the file as it is and its password: a server
//! opens it itself. The system's file dialogs are the [`FileDialogs`] seam.

use super::{contained, Ctx, Entries, Failed, Open, Purpose, Task, GONE};
use crate::plugin_secrets::{ImportPlan, PluginSecrets};
use crate::secret_confirm::{self, Confirm};
use crate::secret_export::{self, Password};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The system's file dialogs, over the window. `None`: the person cancelled it. Each blocks until
/// it is answered.
pub trait FileDialogs {
    fn save_as(&self, suggested: &str) -> Option<PathBuf>;
    fn choose(&self) -> Option<PathBuf>;
}

/// An export and the password that opens it. It never prints.
#[derive(Clone)]
pub struct Sealed {
    pub file: Arc<[u8]>,
    pub password: Password,
}

/// Where the secrets of an import go.
trait Destination {
    /// What [`Destination::apply`] would do now. Writes nothing.
    fn preview(&self, sealed: &Sealed) -> Result<ImportPlan, String>;
    /// Asks the person before `plan` is applied, when it needs their yes.
    fn confirm(&self, plan: &ImportPlan, confirm: &dyn Confirm) -> Result<(), String>;
    /// Stores every secret, or none. Refuses to replace what `agreed`, the plan of
    /// [`Destination::confirm`], did not name.
    fn apply(&self, sealed: &Sealed, agreed: &ImportPlan) -> Result<ImportPlan, String>;
}

/// This computer's keychain.
struct ThisComputer<'a>(&'a PluginSecrets);

impl Destination for ThisComputer<'_> {
    fn preview(&self, sealed: &Sealed) -> Result<ImportPlan, String> {
        self.0
            .import_plan(&secret_export::open(&sealed.file, &sealed.password)?)
    }

    fn confirm(&self, plan: &ImportPlan, confirm: &dyn Confirm) -> Result<(), String> {
        secret_confirm::replace_values(confirm, &plan.replaced)
    }

    fn apply(&self, sealed: &Sealed, agreed: &ImportPlan) -> Result<ImportPlan, String> {
        let secrets = secret_export::open(&sealed.file, &sealed.password)?;
        self.0.import(&secrets, agreed)
    }
}

/// Where the import of `purpose` goes.
fn destination<'a>(purpose: &Purpose, ctx: &Ctx<'a>) -> Result<Box<dyn Destination + 'a>, String> {
    match purpose {
        Purpose::Import => Ok(Box::new(ThisComputer(ctx.store))),
        _ => Err(GONE.into()),
    }
}

/// An import that is done: who asked, and what it did.
pub struct Imported {
    pub opener: String,
    pub plan: ImportPlan,
}

impl Open {
    /// Was this window opened for `task`? Its purpose, else the refusal.
    fn asked_to(&self, task: Task) -> Result<Purpose, String> {
        let purpose = &self.request.purpose;
        (purpose.task() == task)
            .then(|| purpose.clone())
            .ok_or_else(|| GONE.into())
    }
}

impl Entries {
    /// Was the window `label` closed while its work waited for the person?
    fn was_closed(&self, label: &str) -> bool {
        let open = self.open.lock();
        open.get(label).is_none_or(|entry| entry.cancelled)
    }

    /// Writes `names` with their values to an encrypted file, where the person says. The password
    /// and the names are judged before they are asked where. `None`: they cancelled that dialog,
    /// or closed the window meanwhile, and nothing was written. Returns how many went out.
    pub fn export(
        &self,
        label: &str,
        names: &[String],
        (password, again): (&str, &str),
        files: &dyn FileDialogs,
        ctx: &Ctx<'_>,
    ) -> Result<Option<usize>, String> {
        self.begin(label, |open| open.asked_to(Task::Export))?;
        let exported = contained("Writer could not export the secrets", || {
            if names.is_empty() {
                return Err(secret_export::Error::NothingChosen.into());
            }
            let password = Password::chosen(password, again)?;
            ctx.store.values_to_export(names)?;
            let Some(path) = files.save_as(secret_export::FILE_NAME) else {
                return Ok(None);
            };
            if self.was_closed(label) {
                return Ok(None);
            }
            // the values as they are now, not as they were when the dialog opened
            let secrets = ctx.store.values_to_export(names)?;
            write_file(&path, &secret_export::seal(&secrets, &password)?)?;
            Ok(Some(secrets.0.len()))
        });
        let settled = self.settle(label, exported, ctx, |message| {
            failed(Task::Export, message)
        })?;
        Ok(settled.map(|(count, _)| count))
    }

    /// Asks for the file of an import and keeps it. Returns its name, or `None` when the person
    /// cancelled the dialog: a file chosen before stays. What needs no password to be wrong is said
    /// here.
    pub fn choose_file(
        &self,
        label: &str,
        files: &dyn FileDialogs,
    ) -> Result<Option<String>, String> {
        self.begin(label, |open| open.asked_to(Task::Import))?;
        let mut chosen = contained("Writer could not read the file", || {
            files.choose().map(|path| read_file(&path)).transpose()
        });
        self.end(label, false, |open| {
            if let Ok(Some((_, file))) = &mut chosen {
                open.file = Some(file.clone());
                open.sealed = None;
            }
        })?;
        Ok(chosen?.map(|(name, _)| name))
    }

    /// Opens the chosen file with `password` and says what importing it would do. Writes nothing.
    pub fn preview(
        &self,
        label: &str,
        password: &str,
        ctx: &Ctx<'_>,
    ) -> Result<ImportPlan, String> {
        let (purpose, sealed) = self.begin(label, |open| {
            let purpose = open.asked_to(Task::Import)?;
            let file = open.file.clone().ok_or(NO_FILE)?;
            let password = Password::typed(password);
            Ok((purpose, Sealed { file, password }))
        })?;
        let plan = contained(NOT_IMPORTED, || {
            destination(&purpose, ctx)?.preview(&sealed)
        });
        self.end(label, false, |open| {
            open.sealed = plan.is_ok().then_some(sealed);
        })?;
        plan
    }

    /// Imports the file a preview opened, after the person's yes when it replaces something. What is
    /// new and what is replaced is worked out again now. `None`: the window was closed while the
    /// question was up, and nothing was written.
    pub fn import(&self, label: &str, ctx: &Ctx<'_>) -> Result<Option<Imported>, String> {
        let (purpose, sealed) = self.begin(label, |open| {
            let purpose = open.asked_to(Task::Import)?;
            Ok((purpose, open.sealed.clone().ok_or(NO_FILE)?))
        })?;
        let imported = contained(NOT_IMPORTED, || {
            let to = destination(&purpose, ctx)?;
            let plan = to.preview(&sealed)?;
            let answer = to.confirm(&plan, ctx.confirm);
            if self.was_closed(label) {
                return Ok(None);
            }
            answer?;
            to.apply(&sealed, &plan).map(Some)
        });
        let settled = self.settle(label, imported, ctx, |message| {
            failed(Task::Import, message)
        })?;
        Ok(settled.map(|(plan, request)| Imported {
            opener: request.opener,
            plan,
        }))
    }
}

const NO_FILE: &str = "Choose a file.";
const NOT_IMPORTED: &str = "Writer could not import the secrets";

fn failed(task: Task, message: String) -> Failed {
    Failed {
        task,
        name: None,
        message,
    }
}

/// The encrypted `file` at `path`, readable by its owner only. No error carries the path.
fn write_file(path: &Path, file: &str) -> Result<(), String> {
    let name = path.file_name().and_then(|n| n.to_str());
    let (Some(dir), Some(name)) = (path.parent(), name) else {
        return Err("Writer cannot use this file name".into());
    };
    crate::plugins::write_atomic_private(dir, name, file.as_bytes(), 0o600).map_err(|e| {
        let why = e.strip_prefix(&format!("{name}: ")).unwrap_or(&e);
        format!("Writer could not write the file: {why}")
    })
}

/// The name and the bytes of the export at `path`, no more of them than one can have.
fn read_file(path: &Path) -> Result<(String, Arc<[u8]>), String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(secret_export::MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|e| format!("Writer could not read the file: {e}"))?;
    secret_export::check(&bytes)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok((name.into_owned(), bytes.into()))
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
