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
        let (import, openers) = self.with(|ctx| self.entries.import(W, ctx))?;
        if matches!(import, Import::Done(_)) {
            assert_eq!(openers, ["main"]);
        }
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
        let button = message.split(' ').next();
        assert_eq!(Some(yes), button, "it says what it does");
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
    let open_for = |label: &str, opener: &str| {
        let request = Request::transfer(Purpose::Export, opener.into());
        w.entries.open_for(label.into(), request)
    };
    assert_eq!(open_for("a", "main"), None);
    assert_eq!(open_for("b", "main").as_deref(), Some("a"));
    assert!(w.entries.is_open("a") && !w.entries.is_open("b"));
    assert_eq!(open_for("c", "w-2"), None);
    w.entries.cancel("a");
    assert_eq!(open_for("d", "main"), None);
}

// ----- to a paired server -----

/// One call that reached a server, and what it could read in it.
struct Got {
    password: String,
    write: bool,
    values: std::collections::BTreeMap<String, String>,
}

/// A paired server in memory: its own store, opened as `control::secrets_import` does, and what
/// reached it.
#[derive(Default)]
struct Paired {
    store: Mutex<Option<PluginSecrets>>,
    got: Mutex<Vec<Got>>,
    /// Runs in a call, before it is answered; the argument: it is the write.
    during: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
    fails: Mutex<Option<String>>,
}

impl Paired {
    fn import(&self, sealed: &Sealed, agreed: Option<&ImportPlan>) -> Result<Import, String> {
        let secrets = secret_export::open(sealed.text().as_bytes(), sealed.password())?;
        self.got.lock().push(Got {
            password: sealed.password().expose().into(),
            write: agreed.is_some(),
            values: secrets.0.clone(),
        });
        if let Some(during) = self.during.get() {
            during(agreed.is_some());
        }
        if let Some(why) = self.fails.lock().clone() {
            return Err(why);
        }
        let waiting = Default::default();
        let who = ImportFor::Agent { waiting: &waiting };
        let mut store = self.store.lock();
        let store = store.get_or_insert_with(|| PluginSecrets::new(Box::new(Flaky::default())));
        match agreed {
            None => store.import_plan(&secrets, &who).map(Import::Changed),
            Some(agreed) => store.import_secrets(&secrets, &who, agreed, &|| true),
        }
    }

    fn values(&self) -> std::collections::BTreeMap<String, String> {
        let store = self.store.lock();
        store.as_ref().map_or_else(Default::default, |store| {
            store
                .values_to_export(&store.list_ids().unwrap())
                .unwrap()
                .0
        })
    }

    fn wrote(&self) -> usize {
        self.got.lock().iter().filter(|got| got.write).count()
    }
}

impl Destination for Paired {
    fn preview(&self, stand_ins: SecretValues) -> Result<ImportPlan, String> {
        match self.import(&Sealed::once(stand_ins)?, None)? {
            Import::Changed(plan) => Ok(plan),
            other => panic!("{other:?}"),
        }
    }

    fn confirm(&self, plan: &ImportPlan, confirm: &dyn Confirm) -> Result<(), String> {
        let (count, replaced) = (plan.stored().count(), plan.replaced.len());
        secret_confirm::send_to_server(confirm, ("Box", "box:8443"), count, replaced)
    }

    fn apply(
        &self,
        sealed: &Sealed,
        agreed: &ImportPlan,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Import, String> {
        if !wanted() {
            return Ok(Import::Cancelled);
        }
        self.import(sealed, Some(agreed))
    }
}

fn to(server: &Arc<Paired>) -> super::super::Receiver {
    super::super::Receiver {
        id: "host-1".into(),
        name: "Box".into(),
        address: "box:8443".into(),
        destination: server.clone(),
    }
}

impl World {
    /// With one secret the agent may use, one it could use, one that is too short for it and the
    /// others of [`World::with_secrets`].
    fn with_a_server() -> (Self, Arc<Paired>) {
        let w = Self::with_secrets();
        w.store.user_set("SHORT", "seven77").unwrap();
        let agent = &crate::pysandbox::secrets::CONSUMER;
        w.store.set_access("JIRA_TOKEN", agent, true).unwrap();
        let server = Arc::new(Paired::default());
        w.open(Purpose::SendTo(to(&server)));
        (w, server)
    }

    fn preview_send(&self, names: &[&str]) -> Result<ImportPlan, String> {
        let names = names.iter().map(|n| n.to_string()).collect();
        self.with(|ctx| self.entries.preview_send(W, names, ctx))
    }
}

/// The names the agent could use, those it may use ticked; then what the server would do, the
/// question, and one write there. Nothing of it is written here.
#[test]
fn a_send_goes_to_the_server_after_its_preview_and_a_yes() {
    let (w, server) = World::with_a_server();
    let info = w.entries.info(W, &w.store).unwrap();
    assert_eq!(info.task, Task::Send);
    assert_eq!(info.names, ["JIRA_TOKEN", "OTHER"]);
    assert_eq!(info.ticked, ["JIRA_TOKEN"]);
    assert_eq!(info.server.as_deref(), Some("Box"));
    assert_eq!(info.server_address.as_deref(), Some("box:8443"));
    let before = w.document();
    assert_eq!(w.import().unwrap_err(), NO_FILE, "nothing was shown yet");
    let plan = w.preview_send(&["JIRA_TOKEN", "OTHER"]).unwrap();
    assert_eq!(plan.added, ["JIRA_TOKEN", "OTHER"]);
    assert!(server.values().is_empty() && w.asked.lock().is_empty());
    assert_eq!(w.imported(), plan);
    assert_eq!(
        *w.asked.lock(),
        ["Send 2 secrets to \"Box\" at box:8443? Its agent can use them in every project."]
    );
    assert_eq!(server.values()["JIRA_TOKEN"], SENTINEL);
    assert_eq!(server.wrote(), 1);
    assert_eq!(w.document(), before);
    assert!(w.files().is_empty() && !w.entries.is_open(W));
}

/// Every step of a send has a password of its own, and nothing but the server gets one.
#[test]
fn a_send_makes_a_new_password_each_time() {
    let mut all = std::collections::BTreeSet::new();
    let lines = crate::git::log_tests::logged(|| {
        log::warn!("this log is read");
        for _ in 0..2 {
            let (w, server) = World::with_a_server();
            let plan = w.preview_send(&["JIRA_TOKEN"]).unwrap();
            let info = w.entries.info(W, &w.store).unwrap();
            w.imported();
            let seen = format!("{plan:?} {info:?} {:?} {:?}", w.asked.lock(), w.told.lock());
            let got = server.got.lock();
            assert_eq!(
                got.iter().map(|got| got.write).collect::<Vec<_>>(),
                [false, false, true],
                "the preview, the look before the yes, the write"
            );
            for Got { password, .. } in got.iter() {
                assert!(!seen.contains(password) && !w.document().contains(password));
                all.insert(password.clone());
            }
        }
    });
    assert_eq!(all.len(), 6);
    let log = serde_json::to_string(&lines).unwrap();
    assert!(log.contains("this log is read"));
    for hidden in all
        .iter()
        .map(String::as_str)
        .chain([SENTINEL, "JIRA_TOKEN"])
    {
        assert!(!log.contains(hidden), "{hidden}");
    }
}

/// Before the yes a server gets names only, whatever the secrets come from: what it can read has no
/// value of theirs, not even its length. After a no it never had one.
#[test]
fn no_value_leaves_before_the_yes() {
    for from_a_file in [false, true] {
        let (mut w, server) = World::with_a_server();
        let plan = if from_a_file {
            w.has_export_of(&[("JIRA_TOKEN", SENTINEL), ("SHORT", "seven77")]);
            w.open(Purpose::ImportTo(to(&server)));
            w.entries.choose_file(W, &w).unwrap();
            w.preview(PASSWORD).unwrap()
        } else {
            w.preview_send(&["JIRA_TOKEN", "SHORT"]).unwrap()
        };
        assert_eq!((plan.added.len(), plan.skipped.len()), (1, 1));
        w.yes = false;
        assert_eq!(w.import().unwrap_err(), secret_confirm::DECLINED);
        {
            let got = server.got.lock();
            assert_eq!(got.len(), 2, "the preview and the look before the question");
            for got in got.iter() {
                assert!(!got.write && got.password != PASSWORD);
                let values: Vec<&str> = got.values.values().map(String::as_str).collect();
                assert_eq!(values, ["********", ""]);
            }
        }
        w.yes = true;
        w.imported();
        let got = server.got.lock();
        assert_eq!(got.last().unwrap().values["JIRA_TOKEN"], SENTINEL);
        assert_eq!(got.iter().filter(|got| got.write).count(), 1);
    }
}

/// What a stand-in says of a value is what the value says: a plan made of them is the plan.
#[test]
fn stand_ins_give_the_plan_of_the_values() {
    let long = "x".repeat(crate::secret_consumers::rules().agent_min_value_bytes);
    let short = long[1..].to_string();
    let names = ["A_KEY", "lower-case", "HOME", "features", ""];
    let secrets = |value: &str| SecretValues(names.map(|n| (n.into(), value.into())).into());
    let store = PluginSecrets::new(Box::new(Flaky::default()));
    store.user_set("A_KEY", "there").unwrap();
    let waiting = Default::default();
    for value in [long.as_str(), &short, ""] {
        let real = secrets(value);
        for who in [ImportFor::User, ImportFor::Agent { waiting: &waiting }] {
            let plan = |of: &SecretValues| store.import_plan(of, &who).unwrap();
            assert_eq!(plan(&stand_ins(&real).unwrap()), plan(&real), "{value}");
        }
    }
}

/// The question can stay up for long: what goes is what the secrets are at the yes, and when other
/// ones can be used by then, nothing goes and the page shows that.
#[test]
fn what_changed_while_the_person_was_asked_is_sent_as_it_is_or_shown() {
    let (w, server) = World::with_a_server();
    w.preview_send(&["JIRA_TOKEN", "OTHER"]).unwrap();
    w.while_a_dialog_is_up(|w| w.store.user_set("OTHER", "newer-value").unwrap());
    w.imported();
    assert_eq!(server.values()["OTHER"], "newer-value");

    let (w, server) = World::with_a_server();
    w.preview_send(&["JIRA_TOKEN", "OTHER"]).unwrap();
    w.while_a_dialog_is_up(|w| w.store.user_delete("OTHER").unwrap());
    assert!(w.import().unwrap_err().contains("OTHER"));
    assert_eq!(server.wrote(), 0);

    for (name, value) in [("OTHER", "short"), ("SHORT", "long-enough")] {
        let (w, server) = World::with_a_server();
        w.preview_send(&["JIRA_TOKEN", "OTHER", "SHORT"]).unwrap();
        w.while_a_dialog_is_up(move |w| w.store.user_set(name, value).unwrap());
        let now = w.changed();
        assert_eq!(now.added.contains(&"OTHER".to_string()), name != "OTHER");
        assert_eq!(now.added.contains(&"SHORT".to_string()), name == "SHORT");
        assert_eq!(server.wrote(), 0, "{name}");
        assert_eq!(w.imported(), now, "shown now");
    }
}

/// The page says that a secret is skipped, or that it replaces one, and by the time Send is pressed it
/// would add it for every project: nothing is asked, and the page shows that first.
#[test]
fn a_secret_the_page_did_not_call_new_is_shown_before_it_is_added() {
    let (w, server) = World::with_a_server();
    let shown = w.preview_send(&["OTHER", "SHORT"]).unwrap();
    assert_eq!(shown.skipped, ["SHORT"]);
    w.store.user_set("SHORT", "long-enough").unwrap();
    assert_eq!(w.changed().added, ["OTHER", "SHORT"]);
    assert!(w.asked.lock().is_empty() && server.wrote() == 0);

    let (w, server) = World::with_a_server();
    w.preview_send(&["OTHER"]).unwrap();
    w.imported();
    let on_server = |work: &dyn Fn(&PluginSecrets)| work(server.store.lock().as_ref().unwrap());
    w.open(Purpose::SendTo(to(&server)));
    assert_eq!(w.preview_send(&["OTHER"]).unwrap().replaced, ["OTHER"]);
    on_server(&|store| store.user_delete("OTHER").unwrap());
    let asked = w.asked.lock().len();
    assert_eq!(w.changed().added, ["OTHER"]);
    assert_eq!((w.asked.lock().len(), server.wrote()), (asked, 1));
    w.imported();
}

/// The values go as they are when the person says so: one that changed since, or none when it is
/// gone. A feature's own never goes.
#[test]
fn a_send_reads_the_secrets_again_and_never_a_features() {
    let (w, server) = World::with_a_server();
    assert!(w
        .preview_send(&[HOST_TOKENS])
        .unwrap_err()
        .contains("reserved"));
    assert!(w.preview_send(&[]).unwrap_err().contains("at least one"));
    assert!(server.got.lock().is_empty());
    w.preview_send(&["OTHER"]).unwrap();
    w.store.user_set("OTHER", "newer-value").unwrap();
    w.imported();
    assert_eq!(server.values()["OTHER"], "newer-value");

    let (w, server) = World::with_a_server();
    w.preview_send(&["OTHER"]).unwrap();
    w.store.user_delete("OTHER").unwrap();
    assert!(w.import().unwrap_err().contains("OTHER"));
    assert_eq!(server.wrote(), 0);
}

/// Closed at each step until the write is on its way: nothing is written there.
#[test]
fn a_send_whose_window_closed_writes_nothing() {
    for at in ["preview", "look", "question"] {
        let (w, server) = World::with_a_server();
        let (entries, calls) = (w.entries.clone(), Arc::new(Mutex::new(0)));
        let n = match at {
            "preview" => 1,
            "look" => 2,
            _ => 0,
        };
        let closes = move |_| {
            *calls.lock() += 1;
            if *calls.lock() == n {
                entries.cancel(W);
            }
        };
        assert!(server.during.set(Box::new(closes)).is_ok());
        w.preview_send(&["OTHER"]).unwrap();
        if at == "question" {
            w.while_a_dialog_is_up(|w| w.entries.cancel(W));
        }
        let ended = w.with(|ctx| w.entries.import(W, ctx));
        if at == "preview" {
            assert_eq!(ended.unwrap_err(), GONE);
        } else {
            assert_eq!(ended.unwrap().0, Import::Cancelled, "{at}");
        }
        assert_eq!(server.wrote(), 0, "{at}");
        assert!(w.told.lock().is_empty() && !w.entries.is_open(W));
    }
}

/// Closed while the server writes: it cannot be taken back, and the opener hears how it ended.
#[test]
fn a_send_that_outlives_its_window_tells_the_opener() {
    for fails in [false, true] {
        let (w, server) = World::with_a_server();
        w.preview_send(&["OTHER"]).unwrap();
        let entries = w.entries.clone();
        let closes = move |write| {
            if write {
                entries.cancel(W);
            }
        };
        assert!(server.during.set(Box::new(closes)).is_ok());
        if fails {
            let broken = server.clone();
            w.while_a_dialog_is_up(move |_| *broken.fails.lock() = Some("no room".into()));
            assert_eq!(w.import().unwrap_err(), "no room");
            let failed = Failed {
                task: Task::Send,
                name: None,
                message: "no room".into(),
            };
            assert_eq!(*w.told.lock(), [failed]);
        } else {
            assert_eq!(w.imported().added, ["OTHER"]);
            assert!(w.told.lock().is_empty());
        }
    }
}

/// Another window that asked for the same server while this one was open hears it too, done or failed:
/// both show its secrets.
#[test]
fn every_window_that_asked_hears_how_it_ended() {
    for fails in [false, true] {
        let (w, server) = World::with_a_server();
        let joins = |opener: &str| {
            let request = Request::transfer(Purpose::ImportTo(to(&server)), opener.into());
            assert_eq!(w.entries.open_for("x".into(), request).as_deref(), Some(W));
        };
        for opener in ["w-2", "main", "w-2", "w-3"] {
            joins(opener);
        }
        let told = Mutex::new(Vec::new());
        let ended = w.with(|ctx| {
            let ctx = Ctx {
                failed: &|opener, _| told.lock().push(opener.to_string()),
                ..*ctx
            };
            let names = vec!["OTHER".into()];
            w.entries.preview_send(W, names, &ctx).unwrap();
            if fails {
                let (broken, entries) = (server.clone(), w.entries.clone());
                w.while_a_dialog_is_up(move |_| *broken.fails.lock() = Some("no room".into()));
                let closes = move |write| {
                    if write {
                        entries.cancel(W);
                    }
                };
                assert!(server.during.set(Box::new(closes)).is_ok());
            }
            w.entries.import(W, &ctx)
        });
        let all = ["main", "w-2", "w-3"];
        if fails {
            assert_eq!(ended.unwrap_err(), "no room");
            assert_eq!(*told.lock(), all);
        } else {
            assert_eq!(ended.unwrap().1, all);
            assert!(told.lock().is_empty());
        }
    }
}

/// Two windows ask for one server at the same instant: one of them opens it.
#[test]
fn of_two_windows_that_ask_at_once_one_opens() {
    let server = Arc::new(Paired::default());
    for _ in 0..200 {
        let (entries, together) = (Entries::default(), std::sync::Barrier::new(2));
        let ask = |opener: &str| {
            let request = Request::transfer(Purpose::SendTo(to(&server)), opener.into());
            together.wait();
            entries.open_for(format!("of-{opener}"), request)
        };
        let (a, b) = std::thread::scope(|s| {
            let (a, b) = (s.spawn(|| ask("main")), s.spawn(|| ask("w-2")));
            (a.join().unwrap(), b.join().unwrap())
        });
        match (a.as_deref(), b.as_deref()) {
            (None, Some("of-main")) | (Some("of-w-2"), None) => {}
            other => panic!("{other:?}"),
        }
    }
}

/// A file goes to the server as it is. What its agent cannot use is said and stays out, and a file
/// of nothing else asks nothing.
#[test]
fn a_file_goes_to_the_server_without_what_its_agent_cannot_use() {
    let w = World::with_secrets();
    let server = Arc::new(Paired::default());
    w.has_export_of(&[
        ("NEW_A", "from-the-file"),
        ("SHORT", "seven77"),
        ("plug", "from-the-file"),
    ]);
    let before = w.document();
    w.open(Purpose::ImportTo(to(&server)));
    assert_eq!(w.entries.info(W, &w.store).unwrap().task, Task::Import);
    w.entries.choose_file(W, &w).unwrap();
    let wrong = w.preview("another password").unwrap_err();
    assert_eq!(wrong, "Wrong password or damaged file");
    let plan = w.preview(PASSWORD).unwrap();
    assert_eq!((plan.added.len(), plan.replaced.len()), (1, 0));
    assert_eq!(plan.skipped, ["SHORT", "plug"]);
    w.imported();
    assert_eq!(server.values().into_keys().collect::<Vec<_>>(), ["NEW_A"]);
    assert_eq!(w.document(), before, "nothing of it is stored here");

    w.has_export_of(&[("plug", "from-the-file")]);
    let asked = w.asked.lock().len();
    w.open(Purpose::ImportTo(to(&server)));
    w.entries.choose_file(W, &w).unwrap();
    w.preview(PASSWORD).unwrap();
    assert_eq!(w.import().unwrap_err(), NONE_FIT);
    assert_eq!((w.asked.lock().len(), server.wrote()), (asked, 1));
}

/// One window at a time sends to a server, whichever window asked.
#[test]
fn one_window_at_a_time_sends_to_a_server() {
    let (w, server) = World::with_a_server();
    let mut other = to(&server);
    let same = Purpose::ImportTo(other.clone());
    let open_for = |label: &str, opener: &str, purpose: &Purpose| {
        let request = Request::transfer(purpose.clone(), opener.into());
        w.entries.open_for(label.into(), request)
    };
    assert_eq!(open_for("a", "w-2", &same).as_deref(), Some(W));
    other.id = "host-2".into();
    assert_eq!(open_for("b", "w-3", &Purpose::SendTo(other)), None);
    assert_eq!(open_for("c", "w-4", &Purpose::Export), None);
    // it does only that
    assert!(w.export(&["OTHER"], PASSWORD, PASSWORD).is_err());
    assert!(w.preview(PASSWORD).is_err() && w.entries.choose_file(W, &w).is_err());
    w.entries.cancel(W);
    assert_eq!(open_for("d", "w-2", &same), None);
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

/// Only a person in this window exports or imports: no `writer` command, tool, socket command or room
/// reaches the format, the store's two ends of it, or what opens the window. The one other way in is
/// the control channel's `secrets.import`, which only a paired desktop calls, and it is this window
/// that makes one call it. None of it logs a name, and the page has no cryptography.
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
    let host = "control/secrets_import.rs";
    let sender = "features/server/rust/secret_send.rs";
    assert_eq!(naming(&["secret_export::"]), [host, flow]);
    assert_eq!(naming(&["values_to_export("]), ["plugin_secrets.rs", flow]);
    assert_eq!(
        naming(&["import_plan(", "import_secrets("]),
        [host, "plugin_secrets.rs", flow]
    );
    assert_eq!(naming(&["one_time("]), [flow, "secret_export.rs"]);
    // the command: the host's side, its row in the table, the desktop's call and its time limit
    assert_eq!(naming(&["secrets.import\""]), [host, sender]);
    assert_eq!(
        naming(&["secrets_import::"]),
        [
            "control/commands.rs",
            // the time and pairing check of a write, and nothing else of it
            "control/mcp.rs",
            "features/server/rust/control.rs",
            sender
        ]
    );
    // the other command that carries values, those of MCP servers: the host's side, the desktop's
    // call, and nothing else that writes them or opens their window
    let servers = "features/server/rust/mcp_setup.rs";
    assert_eq!(naming(&["\"mcp.set\""]), ["control/mcp.rs", servers]);
    assert_eq!(naming(&["mcp_servers::replace("]), ["control/mcp.rs"]);
    assert_eq!(
        naming(&["feature_replace("]),
        ["agent/mcp_servers.rs", "plugin_secrets.rs"]
    );
    assert_eq!(naming(&["Purpose::Held"]), [servers, "secret_entry.rs"]);
    // the table is reached from the control server only, behind the pairing: called by its path with
    // any argument, or brought in by a `use`
    let reaches_the_table = |code: &str| {
        code.split("commands::").skip(1).any(|after| {
            let brought = after
                .strip_prefix('{')
                .and_then(|list| list.split('}').next());
            brought
                .unwrap_or(after.split([';', ',', '(', ')']).next().unwrap())
                .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '*'))
                .any(|word| ["find", "table", "*"].contains(&word))
        })
    };
    for (reaches, line) in [
        (true, "crate::control::commands::find(name)"),
        (true, "use super::commands::{self, find};"),
        (
            true,
            "use crate::control::commands::{ControlHost, table as all};",
        ),
        (true, "use super::commands::*;"),
        (
            false,
            "use super::commands::{self, ControlHost}; find(name)",
        ),
        (false, "crate::commands::blocking(move || store::find(id))"),
    ] {
        assert_eq!(reaches_the_table(line), reaches, "{line}");
    }
    let reaching = code.iter().filter(|(_, code)| reaches_the_table(code));
    let reaching: Vec<&str> = reaching.map(|(file, _)| file.as_str()).collect();
    assert_eq!(reaching, ["control/server.rs"]);
    assert_eq!(
        naming(&["Purpose::Export", "Purpose::Import", "Purpose::SendTo"]),
        ["commands/plugins.rs", sender, "secret_entry.rs"]
    );
    assert_eq!(
        naming(&["server_secrets_send_open", "server_secrets_import_open"]),
        ["features/server/rust/bindings.rs", sender]
    );
    // (the two of a server have these names in theirs)
    assert_eq!(
        naming(&["secrets_export_open", "secrets_import_open"]),
        [
            "commands/plugins.rs",
            "features/server/rust/bindings.rs",
            sender,
            "lib.rs"
        ]
    );
    for spec in crate::cli::registry::commands() {
        let of_secrets = spec.name.contains("secret");
        let moves = spec.name.contains("export") || spec.name.contains("import");
        assert!(!(of_secrets && moves), "{}", spec.name);
    }
    for file in [flow, sender, "secret_export.rs"] {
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
