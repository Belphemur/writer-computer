//! Export and import through the window's core, over a keychain in memory, a fake confirmation and
//! fake file dialogs that answer with a path in a temporary folder.

use super::super::Request;
use super::*;
use crate::plugin_secrets::{Flaky, SecretValues};
use parking_lot::Mutex;
use std::sync::OnceLock;

const SENTINEL: &str = "sentinel-Zq93-VALUE";
const PASSWORD: &str = "correct horse battery";
const HOST_TOKENS: &str = "features.server.host-tokens";
const W: &str = "secret-entry-w";

type During = Box<dyn Fn(&World) + Send + Sync>;

/// A keychain, the open windows, and what the person answers. `during` runs while a dialog is up.
struct World {
    store: PluginSecrets,
    kc: Flaky,
    entries: Arc<Entries>,
    dir: tempfile::TempDir,
    yes: bool,
    /// The file name the file dialogs answer with; `None` cancels them.
    path: Mutex<Option<String>>,
    dialogs: Mutex<usize>,
    asked: Mutex<Vec<String>>,
    told: Mutex<Vec<Failed>>,
    during: OnceLock<During>,
}

impl World {
    fn new() -> Self {
        let kc = Flaky::default();
        World {
            store: PluginSecrets::new(Box::new(kc.clone())),
            kc,
            entries: Arc::default(),
            dir: tempfile::tempdir().unwrap(),
            yes: true,
            path: Mutex::new(Some("mine.writer-secrets".into())),
            dialogs: Mutex::default(),
            asked: Mutex::default(),
            told: Mutex::default(),
            during: OnceLock::new(),
        }
    }

    /// With two secrets of the user's, a plugin's and a feature's own.
    fn with_secrets() -> Self {
        let w = Self::new();
        w.store.user_set("JIRA_TOKEN", SENTINEL).unwrap();
        w.store.user_set("OTHER", "other-value").unwrap();
        w.store.set("plug", "plug-value").unwrap();
        w.store.feature_set(HOST_TOKENS, "server-keys").unwrap();
        w.store.approve("/vault/Work", &[]).unwrap();
        w
    }

    fn open(&self, purpose: Purpose) {
        self.entries
            .register(W.into(), Request::transfer(purpose, "main".into()));
    }

    fn while_a_dialog_is_up(&self, during: impl Fn(&World) + Send + Sync + 'static) {
        assert!(self.during.set(Box::new(during)).is_ok());
    }

    fn a_dialog_is_up(&self) {
        if let Some(during) = self.during.get() {
            during(self);
        }
    }

    fn with<T>(&self, work: impl FnOnce(&Ctx<'_>) -> T) -> T {
        work(&Ctx {
            store: &self.store,
            confirm: self,
            agent: None,
            feature_set: &|_, _, _| Err("no feature here".into()),
            failed: &|opener, failed| {
                assert_eq!(opener, "main");
                self.told.lock().push(failed.clone());
            },
        })
    }

    fn export(&self, names: &[&str], password: &str, again: &str) -> Result<Option<usize>, String> {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        self.with(|ctx| self.entries.export(W, &names, (password, again), self, ctx))
    }

    fn preview(&self, password: &str) -> Result<ImportPlan, String> {
        self.with(|ctx| self.entries.preview(W, password, ctx))
    }

    fn import(&self) -> Result<Import, String> {
        let (import, opener) = self.with(|ctx| self.entries.import(W, ctx))?;
        assert_eq!(opener, "main");
        Ok(import)
    }

    /// What an import that went through did.
    fn imported(&self) -> ImportPlan {
        match self.import() {
            Ok(Import::Done(plan)) => plan,
            other => panic!("{other:?}"),
        }
    }

    /// The new plan of an import that was refused because the secrets changed.
    fn changed(&self) -> ImportPlan {
        match self.import() {
            Ok(Import::Changed(plan)) => plan,
            other => panic!("{other:?}"),
        }
    }

    /// The window is closed while the next key is derived.
    fn closes_while_a_key_is_made(&self) {
        let entries = self.entries.clone();
        secret_export::MEANWHILE.set(Some(Box::new(move || entries.cancel(W))));
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("mine.writer-secrets")
    }

    fn document(&self) -> String {
        self.kc.inner.documents().concat()
    }

    fn values(&self) -> std::collections::BTreeMap<String, String> {
        let names = self.store.list_ids().unwrap();
        self.store.values_to_export(&names).unwrap().0
    }

    fn files(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(self.dir.path()).unwrap();
        entries.map(|e| e.unwrap().path()).collect()
    }

    /// An export of `secrets` in this world's folder, ready to be chosen.
    fn has_export_of(&self, secrets: &[(&str, &str)]) {
        let secrets = secrets.iter().map(|(n, v)| (n.to_string(), v.to_string()));
        let secrets = SecretValues(secrets.collect());
        let file = secret_export::seal_cheaply(&secrets, &Password::typed(PASSWORD));
        std::fs::write(self.file(), file).unwrap();
    }

    fn previewed(&self) -> ImportPlan {
        self.open(Purpose::Import);
        let name = self.entries.choose_file(W, self).unwrap();
        assert_eq!(name.as_deref(), Some("mine.writer-secrets"));
        self.preview(PASSWORD).unwrap()
    }
}

impl FileDialogs for World {
    fn save_as(&self, suggested: &str) -> Option<PathBuf> {
        assert_eq!(suggested, "secrets.writer-secrets");
        self.choose()
    }

    fn choose(&self) -> Option<PathBuf> {
        *self.dialogs.lock() += 1;
        self.a_dialog_is_up();
        Some(self.dir.path().join(self.path.lock().as_ref()?))
    }
}

impl Confirm for World {
    fn confirm(&self, _: &str, message: &str, yes: &str) -> bool {
        assert_eq!(yes, "Replace");
        self.asked.lock().push(message.into());
        self.a_dialog_is_up();
        self.yes
    }
}

#[test]
fn an_export_goes_to_the_chosen_file_and_holds_what_was_chosen_only() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    let info = w.entries.info(W, &w.store).unwrap();
    assert_eq!(info.task, Task::Export);
    assert_eq!(info.names, ["JIRA_TOKEN", "OTHER", "plug"], "no feature's");
    let before = w.document();
    let count = w.export(&["JIRA_TOKEN", "plug"], PASSWORD, PASSWORD);
    assert_eq!(count.unwrap(), Some(2));
    assert!(!w.entries.is_open(W), "done: the window is over");
    assert_eq!(w.document(), before, "an export changes nothing");
    assert_eq!(w.files(), [w.file()], "one file, no temporary one");
    let file = std::fs::read(w.file()).unwrap();
    let secrets = secret_export::open(&file, &Password::typed(PASSWORD)).unwrap();
    assert_eq!(secrets.0.len(), 2);
    assert_eq!(secrets.0["JIRA_TOKEN"], SENTINEL);
    let text = String::from_utf8(file).unwrap();
    for hidden in [SENTINEL, "JIRA_TOKEN", PASSWORD, "Work", "server-keys"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = w.file().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

/// Called directly too, whatever the page checks: nothing is asked and nothing is written.
#[test]
fn an_export_is_refused_before_the_person_is_asked_where() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    for (names, password, again, why) in [
        (&["JIRA_TOKEN"][..], "", "", "12 characters"),
        (
            &["JIRA_TOKEN"],
            "elevenchars",
            "elevenchars",
            "12 characters",
        ),
        (
            &["JIRA_TOKEN"],
            PASSWORD,
            "correct horse batterY",
            "not the same",
        ),
        (&[], PASSWORD, PASSWORD, "at least one"),
        (&["JIRA_TOKEN", "GONE"], PASSWORD, PASSWORD, "GONE"),
        (&["JIRA_TOKEN", HOST_TOKENS], PASSWORD, PASSWORD, "reserved"),
    ] {
        let error = w.export(names, password, again).unwrap_err();
        assert!(error.contains(why), "{error}");
        assert!(w.entries.is_open(W), "it can be tried again");
    }
    assert_eq!(*w.dialogs.lock(), 0);
    assert!(w.files().is_empty() && w.told.lock().is_empty());
}

#[test]
fn a_cancelled_save_dialog_keeps_the_window_and_a_failed_write_says_why_without_the_path() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    let cancelled = w.path.lock().take();
    assert_eq!(w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap(), None);
    assert!(w.entries.is_open(W) && w.files().is_empty());
    *w.path.lock() = Some("no/such/folder/x.writer-secrets".into());
    let error = w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap_err();
    assert!(error.starts_with("Writer could not write the file: "));
    assert!(!error.contains("folder") && !error.contains("x.writer-secrets"));
    *w.path.lock() = cancelled;
    assert_eq!(w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap(), Some(1));
}

/// A second click while a dialog is up: no second dialog, and the first goes on.
#[test]
fn one_dialog_is_up_at_a_time() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    w.while_a_dialog_is_up(|w| {
        assert_eq!(w.export(&["OTHER"], PASSWORD, PASSWORD), Err(GONE.into()));
    });
    assert_eq!(w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap(), Some(1));
    assert_eq!(*w.dialogs.lock(), 1);

    let w = World::new();
    w.has_export_of(&[("A", "1")]);
    w.open(Purpose::Import);
    w.while_a_dialog_is_up(|w| {
        assert!(w.entries.choose_file(W, w).is_err());
        assert!(w.import().is_err());
    });
    assert!(w.entries.choose_file(W, &w).unwrap().is_some());
    assert_eq!(*w.dialogs.lock(), 1);
}

/// The answer is about the state now: a secret deleted while the dialog was up is not exported from
/// memory, and one that changed goes out as it is.
#[test]
fn an_export_reads_the_secrets_after_the_dialog() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    w.while_a_dialog_is_up(|w| w.store.user_set("OTHER", "newer").unwrap());
    w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap();
    let file = std::fs::read(w.file()).unwrap();
    let secrets = secret_export::open(&file, &Password::typed(PASSWORD)).unwrap();
    assert_eq!(secrets.0["OTHER"], "newer");

    let w = World::with_secrets();
    w.open(Purpose::Export);
    w.while_a_dialog_is_up(|w| w.store.user_delete("OTHER").unwrap());
    assert!(w
        .export(&["OTHER"], PASSWORD, PASSWORD)
        .unwrap_err()
        .contains("OTHER"));
    assert!(w.files().is_empty());
}

/// Closed while a dialog was up: its answer does nothing, and there is no failure to tell.
#[test]
fn a_window_closed_while_a_dialog_is_up_writes_nothing() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    w.while_a_dialog_is_up(|w| w.entries.cancel(W));
    assert_eq!(w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap(), None);
    assert!(w.files().is_empty());

    for yes in [true, false] {
        let mut w = World::with_secrets();
        w.yes = yes;
        w.has_export_of(&[("OTHER", "from-the-file")]);
        w.previewed();
        w.while_a_dialog_is_up(|w| w.entries.cancel(W));
        let before = w.document();
        assert_eq!(w.import().unwrap(), Import::Cancelled);
        assert_eq!(w.asked.lock().len(), 1);
        assert_eq!(w.document(), before);
        assert!(w.told.lock().is_empty() && !w.entries.is_open(W));
    }
}

#[test]
fn an_import_previews_asks_and_replaces_in_one_write() {
    let w = World::with_secrets();
    w.has_export_of(&[
        ("JIRA_TOKEN", "from-the-file-1"),
        ("NEW_A", "from-the-file-2"),
        ("plug", "from-the-file-3"),
    ]);
    let (before, writes) = (w.document(), *w.kc.sets.lock());
    let plan = w.previewed();
    assert_eq!(plan.replaced, ["JIRA_TOKEN", "plug"]);
    assert_eq!(plan.added, ["NEW_A"]);
    assert_eq!(w.document(), before, "a preview writes nothing");
    assert!(w.asked.lock().is_empty());
    assert_eq!(w.imported(), plan);
    assert_eq!(*w.asked.lock(), ["Replace the values of 2 secrets?"]);
    assert_eq!(*w.kc.sets.lock(), writes + 1);
    assert!(!w.entries.is_open(W));
    let entries = w.store.list_entries().unwrap();
    let readers = |id: &str| {
        let entry = entries.iter().find(|e| e.id == id).unwrap();
        entry.consumers.clone()
    };
    assert!(readers("NEW_A").is_empty(), "a new one: nobody");
    assert_eq!(readers("plug"), ["plugins"], "a replaced one: as before");
    let values = w
        .store
        .values_to_export(&["JIRA_TOKEN".into(), "OTHER".into()]);
    let values = values.unwrap().0;
    assert_eq!(values["JIRA_TOKEN"], "from-the-file-1");
    assert_eq!(values["OTHER"], "other-value", "not in the file: kept");
}

#[test]
fn an_import_of_new_secrets_only_asks_nothing() {
    let w = World::with_secrets();
    w.has_export_of(&[("NEW_A", "from-the-file")]);
    assert!(w.previewed().replaced.is_empty());
    assert_eq!(w.imported().added, ["NEW_A"]);
    assert!(w.asked.lock().is_empty());
}

#[test]
fn a_declined_import_changes_nothing_and_can_be_tried_again() {
    let mut w = World::with_secrets();
    w.yes = false;
    w.has_export_of(&[("OTHER", "from-the-file")]);
    w.previewed();
    let before = w.document();
    let declined = w.import().unwrap_err();
    assert_eq!(declined, secret_confirm::DECLINED);
    assert_eq!(w.document(), before);
    assert!(w.entries.is_open(W) && w.told.lock().is_empty());
    w.yes = true;
    assert_eq!(w.imported().replaced, ["OTHER"]);
}

/// Deleted between the preview and the yes: the yes still imports it, as a new one.
#[test]
fn what_is_new_is_worked_out_again_when_the_person_says_yes() {
    let w = World::with_secrets();
    w.has_export_of(&[("OTHER", "from-the-file")]);
    assert_eq!(w.previewed().replaced, ["OTHER"]);
    w.while_a_dialog_is_up(|w| w.store.user_delete("OTHER").unwrap());
    assert_eq!(w.imported().added, ["OTHER"]);
}

/// The other way round: a name that came while the question was up was not in it, so its value and
/// its reader are not joined. The page is given the new plan, and the next click asks about it too.
#[test]
fn a_secret_that_came_while_the_person_was_asked_is_not_replaced() {
    let w = World::with_secrets();
    w.has_export_of(&[
        ("OTHER", "from-the-file-1"),
        ("late-key", "from-the-file-2"),
    ]);
    assert_eq!(w.previewed().added, ["late-key"]);
    let before = w.values();
    w.while_a_dialog_is_up(|w| w.store.set("late-key", "a-plugins").unwrap());
    assert_eq!(w.changed().replaced, ["OTHER", "late-key"]);
    let values = w.values();
    assert_eq!(values["late-key"], "a-plugins");
    assert_eq!(values["OTHER"], before["OTHER"], "nothing of it");
    assert!(w.entries.is_open(W) && w.told.lock().is_empty());
    assert_eq!(w.imported().replaced, ["OTHER", "late-key"]);
    assert_eq!(
        *w.asked.lock(),
        [
            "Replace the value of \"OTHER\"?",
            "Replace the values of 2 secrets?"
        ]
    );
}

/// The page still says "Adds late-key, no access" when Import is pressed, and a plugin made the
/// name since: nothing is asked, as a count would not say it, and nothing is written.
#[test]
fn a_secret_that_came_after_the_preview_is_shown_before_it_is_asked_about() {
    let mut w = World::with_secrets();
    w.has_export_of(&[
        ("OTHER", "from-the-file-1"),
        ("late-key", "from-the-file-2"),
    ]);
    let shown = w.previewed();
    assert_eq!(
        (shown.added, shown.replaced),
        (vec!["late-key".into()], vec!["OTHER".into()])
    );
    w.store.set("late-key", "a-plugins").unwrap();
    let before = w.document();
    let now = w.changed();
    assert_eq!(now.replaced, ["OTHER", "late-key"]);
    assert!(now.added.is_empty());
    assert!(w.asked.lock().is_empty());
    assert_eq!(w.document(), before);
    // shown now: the next press asks, and a no is a no
    w.yes = false;
    assert_eq!(w.import().unwrap_err(), secret_confirm::DECLINED);
    assert_eq!(*w.asked.lock(), ["Replace the values of 2 secrets?"]);
    assert_eq!(w.document(), before);
}

/// Deleted and made again by a plugin while the question was up: the name is the same, but the
/// plugin reads it now.
#[test]
fn a_secret_a_plugin_made_again_while_the_person_was_asked_is_not_replaced() {
    let w = World::new();
    w.store.user_set("hand-made", SENTINEL).unwrap();
    w.has_export_of(&[("hand-made", "from-the-file")]);
    assert_eq!(w.previewed().replaced, ["hand-made"]);
    w.while_a_dialog_is_up(|w| {
        w.store.user_delete("hand-made").unwrap();
        w.store.set("hand-made", "a-plugins").unwrap();
    });
    assert_eq!(w.changed().replaced, ["hand-made"]);
    assert_eq!(w.values()["hand-made"], "a-plugins");
}

#[test]
fn a_wrong_password_or_file_is_refused_and_the_window_goes_on_asking() {
    let w = World::with_secrets();
    w.has_export_of(&[("OTHER", "from-the-file")]);
    let before = w.document();
    w.open(Purpose::Import);
    assert_eq!(w.preview(PASSWORD).unwrap_err(), NO_FILE);
    // a file that is no export is said when it is chosen
    std::fs::write(w.dir.path().join("note.md"), "# A note").unwrap();
    *w.path.lock() = Some("note.md".into());
    let error = w.entries.choose_file(W, &w).unwrap_err();
    assert_eq!(error, "This is not a Writer export");
    *w.path.lock() = Some("gone".into());
    let error = w.entries.choose_file(W, &w).unwrap_err();
    assert!(error.starts_with("Writer could not read the file"));
    *w.path.lock() = Some("mine.writer-secrets".into());
    w.entries.choose_file(W, &w).unwrap().unwrap();
    assert_eq!(
        w.preview("another password").unwrap_err(),
        "Wrong password or damaged file"
    );
    // nothing was opened, so there is nothing to import
    assert_eq!(w.import().unwrap_err(), NO_FILE);
    // a cancelled dialog keeps the file chosen before
    *w.path.lock() = None;
    assert_eq!(w.entries.choose_file(W, &w).unwrap(), None);
    w.preview(PASSWORD).unwrap();
    assert_eq!(w.document(), before);
}

/// The window is gone when the write fails: the opener hears it, without a name or a value.
#[test]
fn an_import_that_fails_after_its_window_closed_is_told_to_the_opener() {
    /// Closes the window when the store is written, then refuses the write.
    struct Closing(Flaky, Arc<Entries>);
    impl crate::plugin_secrets::SecretBackend for Closing {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.0.get(account)
        }
        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            self.1.cancel(W);
            Err("keychain locked".into())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.0.delete(account)
        }
    }
    let w = World::with_secrets();
    w.has_export_of(&[("NEW_A", SENTINEL)]);
    let entries = Arc::new(Entries::default());
    let store = PluginSecrets::new(Box::new(Closing(w.kc.clone(), entries.clone())));
    entries.register(W.into(), Request::transfer(Purpose::Import, "main".into()));
    let error = w.with(|ctx| {
        let ctx = Ctx {
            store: &store,
            ..*ctx
        };
        entries.choose_file(W, &w).unwrap();
        entries.preview(W, PASSWORD, &ctx).unwrap();
        entries.import(W, &ctx).err().unwrap()
    });
    assert_eq!(error, "keychain locked");
    assert_eq!(
        *w.told.lock(),
        [Failed {
            task: Task::Import,
            name: None,
            message: "keychain locked".into()
        }]
    );
    assert!(entries.info(W, &store).is_err(), "settled");
}

#[test]
fn a_locked_keychain_keeps_the_window_and_what_was_there() {
    let w = World::with_secrets();
    w.has_export_of(&[("OTHER", "from-the-file")]);
    w.previewed();
    let before = w.document();
    *w.kc.fail_set.lock() = Some("keychain locked".into());
    assert_eq!(w.import().unwrap_err(), "keychain locked");
    assert_eq!(w.document(), before);
    assert!(w.entries.is_open(W));
    *w.kc.fail_set.lock() = None;
    w.imported();
}

/// Each window does what it was opened for, and no other window does it for it.
#[test]
fn a_window_does_only_what_it_was_opened_for() {
    let w = World::with_secrets();
    let before = w.document();
    let submit = |w: &World| {
        w.with(|ctx| {
            let (name, value) = (Some("A".into()), Some("value".into()));
            w.entries.submit(W, name, value, ctx)
        })
    };
    w.open(Purpose::Export);
    assert!(w.entries.choose_file(W, &w).is_err());
    assert!(w.preview(PASSWORD).is_err() && w.import().is_err());
    assert!(submit(&w).is_err());
    w.open(Purpose::Import);
    assert!(w.export(&["OTHER"], PASSWORD, PASSWORD).is_err());
    assert!(submit(&w).is_err());
    w.open(Purpose::Settings);
    assert!(w.export(&["OTHER"], PASSWORD, PASSWORD).is_err());
    assert!(w.entries.choose_file(W, &w).is_err());
    assert_eq!(*w.dialogs.lock(), 0);
    assert_eq!(w.document(), before);
}

/// A click on Export… or Import… shows the window that is there.
#[test]
fn the_window_an_opener_has_open_is_found_again() {
    let w = World::new();
    assert_eq!(w.entries.open_for("main"), None);
    w.open(Purpose::Export);
    assert_eq!(w.entries.open_for("main").as_deref(), Some(W));
    assert_eq!(w.entries.open_for("w-2"), None);
    w.entries.cancel(W);
    assert_eq!(w.entries.open_for("main"), None);
}

/// The key of an import is derived for the preview and not again: the import reads what it opened.
#[test]
fn one_import_derives_one_key() {
    let w = World::with_secrets();
    w.has_export_of(&[("OTHER", "from-the-file")]);
    w.previewed();
    let again = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = again.clone();
    secret_export::MEANWHILE.set(Some(Box::new(move || seen.set(true))));
    w.imported();
    assert!(!again.get());
    secret_export::MEANWHILE.take();
}

/// Making the key takes its time, and the write comes after it: a window closed meanwhile writes
/// nothing.
#[test]
fn a_window_closed_while_the_file_is_encrypted_writes_nothing() {
    let w = World::with_secrets();
    w.open(Purpose::Export);
    w.closes_while_a_key_is_made();
    assert_eq!(w.export(&["OTHER"], PASSWORD, PASSWORD).unwrap(), None);
    assert!(w.files().is_empty() && w.told.lock().is_empty());
    assert!(!w.entries.is_open(W));
}

/// The keychain can take its time too: closed while an import looks at what is there, it asks
/// nothing, and it writes nothing where there is nothing to ask.
#[test]
fn a_window_closed_while_the_import_is_prepared_asks_and_writes_nothing() {
    /// Closes the window when the store is read.
    struct Closing(Flaky, Arc<Entries>);
    impl crate::plugin_secrets::SecretBackend for Closing {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.1.cancel(W);
            self.0.get(account)
        }
        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            self.0.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.0.delete(account)
        }
    }
    for name in ["OTHER", "NEW_A"] {
        let w = World::with_secrets();
        w.has_export_of(&[(name, "from-the-file")]);
        w.previewed();
        let before = w.document();
        let store = PluginSecrets::new(Box::new(Closing(w.kc.clone(), w.entries.clone())));
        let import = w.with(|ctx| {
            let ctx = Ctx {
                store: &store,
                ..*ctx
            };
            w.entries.import(W, &ctx).unwrap().0
        });
        assert_eq!(import, Import::Cancelled, "{name}");
        assert!(w.asked.lock().is_empty() && w.told.lock().is_empty());
        assert_eq!(w.document(), before);
    }
}

/// A pipe somebody put where the file was is refused at once: nobody writes in it.
#[cfg(unix)]
#[test]
fn a_pipe_is_refused_and_not_waited_on() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join("mine.writer-secrets");
    let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: a path we own
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(read_file(&pipe).map(|(name, _)| name)));
    let read = told.recv_timeout(std::time::Duration::from_secs(5));
    let error = read.expect("it waits for a writer").unwrap_err();
    assert_eq!(error, "Writer could not read the file: not a regular file");
}

/// The person's own link to a file is followed.
#[cfg(unix)]
#[test]
fn a_link_the_person_picks_leads_to_its_file() {
    let w = World::with_secrets();
    w.has_export_of(&[("OTHER", "from-the-file")]);
    std::os::unix::fs::symlink(w.file(), w.dir.path().join("link")).unwrap();
    assert_eq!(read_file(&w.dir.path().join("link")).unwrap().0, "link");
}

/// No value and no password reaches the log or a file beside the export, and the export holds
/// neither as it is.
#[test]
fn an_export_and_an_import_leave_no_value_in_the_log_or_beside_the_file() {
    let lines = crate::git::log_tests::logged(|| {
        log::warn!("this log is read");
        let w = World::with_secrets();
        w.open(Purpose::Export);
        w.export(&["JIRA_TOKEN"], PASSWORD, PASSWORD).unwrap();
        w.open(Purpose::Import);
        w.entries.choose_file(W, &w).unwrap();
        assert!(w.preview("another password").is_err());
        w.preview(PASSWORD).unwrap();
        w.imported();
        assert_eq!(w.files(), [w.file()]);
        let file = std::fs::read_to_string(w.file()).unwrap();
        assert!(!file.contains(SENTINEL) && !file.contains(PASSWORD));
    });
    let log = serde_json::to_string(&lines).unwrap();
    assert!(log.contains("this log is read"));
    for hidden in [SENTINEL, PASSWORD, "another password", "JIRA_TOKEN"] {
        assert!(!log.contains(hidden), "{hidden}");
    }
}

/// Only a person in this window exports or imports: no `writer` command, tool, socket command, room
/// or feature reaches the format, the store's two ends of it, or what opens the window. None of it
/// logs, and the page has no cryptography.
#[test]
fn nothing_but_this_window_exports_or_imports() {
    let code = crate::path_inventory_tests::live_code();
    let naming = |words: &[&str]| -> Vec<&str> {
        let named = code
            .iter()
            .filter(|(_, code)| words.iter().any(|w| code.contains(w)));
        named.map(|(file, _)| file.as_str()).collect()
    };
    let flow = "secret_entry/transfer.rs";
    assert_eq!(naming(&["secret_export::"]), [flow]);
    assert_eq!(
        naming(&["values_to_export(", "import_plan(", "import_secrets("]),
        ["plugin_secrets.rs", flow]
    );
    assert_eq!(
        naming(&["Purpose::Export", "Purpose::Import"]),
        ["commands/plugins.rs", "secret_entry.rs", flow]
    );
    assert_eq!(
        naming(&["secrets_export_open", "secrets_import_open"]),
        ["commands/plugins.rs", "lib.rs"]
    );
    for spec in crate::cli::registry::commands() {
        let of_secrets = spec.name.contains("secret");
        let moves = spec.name.contains("export") || spec.name.contains("import");
        assert!(!(of_secrets && moves), "{}", spec.name);
    }
    for file in [flow, "secret_export.rs"] {
        for logs in ["log::", "tracing::", "println!", "dbg!"] {
            assert!(!code[file].contains(logs), "{file}: {logs}");
        }
    }
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/secret-entry");
    for entry in std::fs::read_dir(page).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        for word in ["crypto.", "subtle", "argon2", "aes-"] {
            assert!(!text.to_lowercase().contains(word), "{word}");
        }
    }
}
