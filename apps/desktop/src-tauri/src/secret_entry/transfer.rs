//! Export and import in the secret-entry window (ADR 2026-12-31 "Export and import secrets in one
//! encrypted file"). The format is `secret_export`; this is what the window does with it: which
//! names go into a file, where the person saves it, what a file would do to a store, and the one
//! write after their yes. A path stays in Rust, and the page gets a file's name only.
//!
//! An import goes to a [`Destination`], which gets the file as it is and its password: a server
//! opens it itself. A send is an import with no file on any disk: the chosen secrets are sealed in
//! memory with a password made for it ([`Password::one_time`]). What an import would do is asked with
//! [`stand_ins`]: no value, no file and no password of the person's leaves this module before their
//! yes. The system's file dialogs are the [`FileDialogs`] seam.

use super::{contained, Ctx, Entries, Failed, Open, Purpose, Task, GONE};
use crate::plugin_secrets::{Import, ImportFor, ImportPlan, PluginSecrets, SecretValues};
use crate::secret_confirm::{self, Confirm};
use crate::secret_export::{self, Password};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The system's file dialogs, over the window. `None`: the person cancelled it. Each blocks until
/// it is answered.
pub trait FileDialogs {
    fn save_as(&self, suggested: &str) -> Option<PathBuf>;
    fn choose(&self) -> Option<PathBuf>;
}

/// An export and the password that opens it. It never prints.
#[derive(Clone)]
pub struct Sealed {
    file: Arc<[u8]>,
    password: Password,
    /// What is in it, once this computer opened it: its key is derived once for a window. It goes
    /// with the window, as the password does.
    opened: Arc<OnceLock<SecretValues>>,
}

impl Sealed {
    fn new(file: Arc<[u8]>, password: Password) -> Self {
        Self {
            file,
            password,
            opened: Arc::default(),
        }
    }

    /// `secrets` in memory, with a password made for this one time.
    pub fn once(secrets: SecretValues) -> Result<Self, String> {
        let password = Password::one_time()?;
        let file = secret_export::seal(&secrets, &password)?;
        let sealed = Self::new(file.into_bytes().into(), password);
        let _ = sealed.opened.set(secrets);
        Ok(sealed)
    }

    /// The export as text: `check` or `seal` made sure that it is.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.file)
    }

    pub fn password(&self) -> &Password {
        &self.password
    }

    fn open(&self) -> Result<&SecretValues, secret_export::Error> {
        if let Some(secrets) = self.opened.get() {
            return Ok(secrets);
        }
        let secrets = secret_export::open(&self.file, &self.password)?;
        Ok(self.opened.get_or_init(|| secrets))
    }
}

/// Where the secrets of an import come from.
#[derive(Clone)]
enum Source {
    File(Sealed),
    /// This computer's own, as they are when they are read.
    Here(Vec<String>),
}

impl Source {
    /// The secrets themselves, for the write.
    fn sealed(&self, store: &PluginSecrets) -> Result<Sealed, String> {
        match self {
            Source::File(sealed) => Ok(sealed.clone()),
            Source::Here(names) => Sealed::once(store.values_to_export(names)?),
        }
    }

    fn stand_ins(&self, store: &PluginSecrets) -> Result<SecretValues, String> {
        match self {
            Source::File(sealed) => stand_ins(sealed.open()?),
            Source::Here(names) => stand_ins(&store.values_to_export(names)?),
        }
    }
}

/// What the plan of an import depends on: the names of `secrets`, each with a made-up value that the
/// agent could use when it could use the real one. They tell a server nothing else.
fn stand_ins(secrets: &SecretValues) -> Result<SecretValues, String> {
    let usable = |name: &str, value: &str| {
        let consumer = &crate::pysandbox::secrets::CONSUMER;
        (consumer.check)(name, value).is_ok()
    };
    let long_enough = "*".repeat(crate::secret_consumers::rules().agent_min_value_bytes);
    let mut out = SecretValues::default();
    for (name, value) in &secrets.0 {
        let fits = usable(name, value);
        let stand_in = if fits { long_enough.as_str() } else { "" };
        if usable(name, stand_in) != fits {
            return Err(NOT_IMPORTED.into());
        }
        out.0.insert(name.clone(), stand_in.into());
    }
    Ok(out)
}

/// What the page was shown that importing `source` does: what the person's yes covers.
#[derive(Clone)]
pub struct Previewed {
    source: Source,
    shown: ImportPlan,
}

/// Where the secrets of an import go.
pub trait Destination {
    /// What [`Destination::apply`] would do now with secrets that `stand_ins` stand for
    /// ([`stand_ins`]). Writes nothing.
    fn preview(&self, stand_ins: SecretValues) -> Result<ImportPlan, String>;
    /// Asks the person before `plan` is applied, when it needs their yes.
    fn confirm(&self, plan: &ImportPlan, confirm: &dyn Confirm) -> Result<(), String>;
    /// Stores every secret, or none: nothing when `agreed`, the plan of [`Destination::confirm`],
    /// does not cover it any more, or when it is not `wanted`, asked right before the write.
    fn apply(
        &self,
        sealed: &Sealed,
        agreed: &ImportPlan,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Import, String>;
}

/// This computer's keychain.
struct ThisComputer<'a>(&'a PluginSecrets);

impl Destination for ThisComputer<'_> {
    fn preview(&self, stand_ins: SecretValues) -> Result<ImportPlan, String> {
        self.0.import_plan(&stand_ins, &ImportFor::User)
    }

    fn confirm(&self, plan: &ImportPlan, confirm: &dyn Confirm) -> Result<(), String> {
        secret_confirm::replace_values(confirm, &plan.replaced)
    }

    fn apply(
        &self,
        sealed: &Sealed,
        agreed: &ImportPlan,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Import, String> {
        self.0
            .import_secrets(sealed.open()?, &ImportFor::User, agreed, wanted)
    }
}

/// Where the import of `purpose` goes: a paired server, else `here`.
fn destination<'a>(purpose: &'a Purpose, here: &'a ThisComputer<'_>) -> &'a dyn Destination {
    match purpose.receiver() {
        Some(to) => &*to.destination,
        None => here,
    }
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
    /// or closed the window before the write began, and nothing was written. Returns how many went
    /// out.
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
            let file = secret_export::seal(&secrets, &password)?;
            // asked again: making the key takes its time
            if self.was_closed(label) {
                return Ok(None);
            }
            write_file(&path, &file)?;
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
                open.previewed = None;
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
        self.show(label, ctx, |open| {
            let purpose = open.asked_to(Task::Import)?;
            let file = open.file.clone().ok_or(NO_FILE)?;
            let sealed = Sealed::new(file, Password::typed(password));
            Ok((purpose, Source::File(sealed)))
        })
    }

    /// Says what sending `names` to the window's server would do there. Writes nothing.
    pub fn preview_send(
        &self,
        label: &str,
        names: Vec<String>,
        ctx: &Ctx<'_>,
    ) -> Result<ImportPlan, String> {
        self.show(label, ctx, |open| {
            Ok((open.asked_to(Task::Send)?, Source::Here(names)))
        })
    }

    /// Works out what importing the source of `accept` does, and keeps it as what the page shows.
    fn show(
        &self,
        label: &str,
        ctx: &Ctx<'_>,
        accept: impl FnOnce(&Open) -> Result<(Purpose, Source), String>,
    ) -> Result<ImportPlan, String> {
        let (purpose, source) = self.begin(label, accept)?;
        let plan = contained(NOT_IMPORTED, || {
            let here = ThisComputer(ctx.store);
            destination(&purpose, &here).preview(source.stand_ins(ctx.store)?)
        });
        self.end(label, false, |open| {
            let shown = plan.as_ref().ok().cloned();
            open.previewed = shown.map(|shown| Previewed { source, shown });
        })?;
        plan
    }

    /// Imports what a preview showed, after the person's yes when it needs one, and says how it ended
    /// and, when it is done, which windows asked. What it does is worked out again now: when the page
    /// was shown less, nothing is asked or written, and the page gets the new plan to show. So it is
    /// when other secrets can be used by the time of the yes, which is for their values of then.
    pub fn import(&self, label: &str, ctx: &Ctx<'_>) -> Result<(Import, Vec<String>), String> {
        let (purpose, previewed) = self.begin(label, |open| {
            let previewed = open.previewed.clone().ok_or(NO_FILE)?;
            Ok((open.request.purpose.clone(), previewed))
        })?;
        let task = purpose.task();
        let Previewed { source, shown } = previewed;
        let import = contained(NOT_IMPORTED, || {
            let here = ThisComputer(ctx.store);
            let to = destination(&purpose, &here);
            let asked = source.stand_ins(ctx.store)?;
            let plan = to.preview(SecretValues(asked.0.clone()))?;
            if self.was_closed(label) {
                return Ok(Import::Cancelled);
            }
            if !plan.covered_by(&shown) {
                return Ok(Import::Changed(plan));
            }
            if plan.stored().next().is_none() {
                return Err(NONE_FIT.into());
            }
            let answer = to.confirm(&plan, ctx.confirm);
            if self.was_closed(label) {
                return Ok(Import::Cancelled);
            }
            answer?;
            // read once: what is judged here is what is sent
            let sealed = source.sealed(ctx.store)?;
            let now = stand_ins(sealed.open()?)?;
            if now.0 != asked.0 {
                return to.preview(now).map(Import::Changed);
            }
            to.apply(&sealed, &plan, &|| !self.was_closed(label))
        });
        if let Ok(Import::Changed(plan)) = import {
            let shown = plan.clone();
            self.end(label, false, |open| {
                open.previewed = Some(Previewed { source, shown });
            })?;
            return Ok((Import::Changed(plan), Vec::new()));
        }
        let done = import.map(|import| matches!(import, Import::Done(_)).then_some(import));
        let settled = self.settle(label, done, ctx, |message| failed(task, message))?;
        Ok(match settled {
            Some((done, open)) => (done, open.openers()),
            None => (Import::Cancelled, Vec::new()),
        })
    }
}

const NO_FILE: &str = "Choose a file.";
const NONE_FIT: &str = "The server's agent can use none of these secrets";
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

/// The name and the bytes of the export at `path`, no more of them than one can have. No error
/// carries the path.
fn read_file(path: &Path) -> Result<(String, Arc<[u8]>), String> {
    let bytes = crate::open_folder::read_picked(path, secret_export::MAX_FILE_BYTES as u64)
        .map_err(|e| format!("Writer could not read the file: {e}"))?;
    secret_export::check(&bytes)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok((name.into_owned(), bytes.into()))
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
