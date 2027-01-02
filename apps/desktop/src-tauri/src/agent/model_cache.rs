//! The last model list a backend's program gave, kept in Writer's own app data so the model chip
//! can show it at once after a restart without running the program (spec
//! `SPECs/native-agent-spec.md` section 7). Tauri-free.
//!
//! Only the model rows are kept (`AgentModel`: ids, names, descriptions, effort levels), never
//! the rest of the program's answer. One file per backend, `<app data>/agent-models/<id>.json`,
//! written atomically; a missing, unreadable or foreign file is "no list known". Only Settings
//! (opening it, Retry, Re-detect) asks the program again; a first launch with no file may ask
//! once (the web decides).

use super::backend::{AgentModel, BackendOps, ModelsCtx, ModelsFailure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const FOLDER: &str = "agent-models";
/// The shape of the file. Version 1 had no `images` and `pdfs`: its rows are read as "the program
/// does not say". Any other version is "no list known"; both are rewritten at the next refresh.
const VERSION: u32 = 2;
const OLDEST: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    models: Vec<AgentModel>,
}

/// A backend id is a plain word: it names a file, so nothing else may.
fn file_name(backend: &str) -> Option<String> {
    let plain = !backend.is_empty()
        && backend
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    plain.then(|| format!("{backend}.json"))
}

fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join(FOLDER)
}

/// The list the backend gave last, or `None` (no file, unreadable, another version, or empty).
pub fn read(data_dir: &Path, backend: &str) -> Option<Vec<AgentModel>> {
    stored(data_dir, backend).map(|stored| stored.models)
}

/// Is there a list of this version: one that says what its models read, where the program does?
pub fn is_current(data_dir: &Path, backend: &str) -> bool {
    stored(data_dir, backend).is_some_and(|stored| stored.version == VERSION)
}

fn stored(data_dir: &Path, backend: &str) -> Option<Stored> {
    let path = folder(data_dir).join(file_name(backend)?);
    let stored: Stored = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    ((OLDEST..=VERSION).contains(&stored.version) && !stored.models.is_empty()).then_some(stored)
}

/// Keeps `models` as the backend's last list, atomically. An empty list is never kept (it would
/// hide the last good one).
pub fn write(data_dir: &Path, backend: &str, models: &[AgentModel]) -> Result<(), String> {
    let name = file_name(backend).ok_or("bad backend id")?;
    if models.is_empty() {
        return Ok(());
    }
    let dir = folder(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.kind().to_string())?;
    let body = serde_json::to_vec_pretty(&Stored {
        version: VERSION,
        models: models.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    crate::plugins::write_atomic(&dir, &name, &body)
}

/// Drops the backend's kept list: its login or its program changed, so what it can run did too and
/// the next reader asks it.
pub fn forget(data_dir: &Path, backend: &str) {
    let Some(name) = file_name(backend) else {
        return;
    };
    match std::fs::remove_file(folder(data_dir).join(name)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!(target: "agent", "agent: an old model list was not removed: {}", e.kind());
        }
        _ => {}
    }
}

/// Keeps `models` as the backend's last list; one that cannot be written is logged, and the last
/// one stays.
pub fn keep(data_dir: Option<&Path>, backend: &str, models: &[AgentModel]) {
    if let Some(Err(e)) = data_dir.map(|dir| write(dir, backend, models)) {
        log::warn!(target: "agent", "agent: the model list was not kept: {e}");
    }
}

/// Asks the backend's program for its models and keeps the answer ([`keep`]). A failure keeps
/// nothing: the last list stays.
pub fn ask_and_keep(
    ops: &dyn BackendOps,
    ctx: &ModelsCtx<'_>,
    data_dir: Option<&Path>,
    backend: &str,
) -> Result<Vec<AgentModel>, ModelsFailure> {
    let models = ops.models(ctx)?;
    keep(data_dir, backend, &models);
    Ok(models)
}

/// One probe of a program at a time. A caller that arrives while one runs waits for it and takes
/// the list it kept (`reuse`) only when that probe succeeded and asked the same program (`key`):
/// after a failure, or for another program, it probes itself, so a failed refresh is never
/// answered with an older list as if it were the new one.
#[derive(Default)]
pub struct Probes {
    /// Held for the length of a probe; what it holds is the last probe that succeeded.
    running: Mutex<Option<Success>>,
    finished: AtomicU64,
}

/// The probe that last succeeded: its place in `finished` and the program it asked.
struct Success {
    at: u64,
    key: String,
}

impl Probes {
    pub fn run<T, E>(
        &self,
        key: &str,
        reuse: impl FnOnce() -> Option<T>,
        probe: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let seen = self.finished.load(Ordering::SeqCst);
        let mut turn = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if turn.as_ref().is_some_and(|s| s.at > seen && s.key == key) {
            if let Some(kept) = reuse() {
                return Ok(kept);
            }
        }
        let answer = probe();
        let at = self.finished.fetch_add(1, Ordering::SeqCst) + 1;
        if answer.is_ok() {
            *turn = Some(Success {
                at,
                key: key.to_string(),
            });
        }
        answer
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    /// The kept list as the version before this one wrote it.
    pub(crate) fn make_old(data_dir: &Path, backend: &str) {
        let path = folder(data_dir).join(file_name(backend).unwrap());
        let mut stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        stored["version"] = OLDEST.into();
        std::fs::write(&path, stored.to_string()).unwrap();
    }

    pub(crate) fn forget(data_dir: &Path, backend: &str) {
        std::fs::remove_file(folder(data_dir).join(file_name(backend).unwrap())).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn model(id: &str) -> AgentModel {
        AgentModel {
            id: id.into(),
            resolves_to: Some(format!("claude-{id}")),
            label: id.to_uppercase(),
            description: Some("a line".into()),
            supports_effort: true,
            effort_levels: vec!["low".into(), "high".into()],
            images: Some(true),
            pdfs: Some(false),
        }
    }

    #[test]
    fn the_last_list_is_read_back_without_a_program() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path(), "claude"), None);
        let rows = vec![model("default"), model("opus")];
        write(dir.path(), "claude", &rows).unwrap();
        assert_eq!(read(dir.path(), "claude"), Some(rows.clone()));
        // one file per backend, in the app data folder, and no stray temp file
        assert_eq!(read(dir.path(), "other"), None);
        let names: Vec<_> = std::fs::read_dir(dir.path().join("agent-models"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["claude.json"]);
        // a newer list replaces it
        write(dir.path(), "claude", &[model("fable")]).unwrap();
        assert_eq!(read(dir.path(), "claude"), Some(vec![model("fable")]));
    }

    /// Only the model rows are kept: whatever else a caller's answer carried never reaches the file.
    #[test]
    fn only_the_model_rows_are_written() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "claude", &[model("opus")]).unwrap();
        let raw = std::fs::read_to_string(dir.path().join("agent-models/claude.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["models", "version"]);
        let mut row: Vec<_> = value["models"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        row.sort();
        assert_eq!(
            row,
            [
                "description",
                "effortLevels",
                "id",
                "images",
                "label",
                "pdfs",
                "resolvesTo",
                "supportsEffort"
            ]
        );
    }

    #[test]
    fn an_empty_or_unreadable_file_is_no_list_and_an_empty_list_keeps_the_last_good_one() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "claude", &[model("opus")]).unwrap();
        write(dir.path(), "claude", &[]).unwrap();
        assert_eq!(read(dir.path(), "claude"), Some(vec![model("opus")]));
        let path = dir.path().join("agent-models/claude.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(read(dir.path(), "claude"), None);
        std::fs::write(&path, r#"{"version":99,"models":[]}"#).unwrap();
        assert_eq!(read(dir.path(), "claude"), None);
    }

    #[test]
    fn a_list_of_version_1_is_still_known_and_does_not_say_what_its_models_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("agent-models")).unwrap();
        let old = r#"{"version":1,"models":[{"id":"opus","resolvesTo":null,"label":"Opus",
            "description":null,"supportsEffort":false,"effortLevels":[]}]}"#;
        std::fs::write(dir.path().join("agent-models/claude.json"), old).unwrap();
        let kept = read(dir.path(), "claude").unwrap();
        assert_eq!((kept[0].images, kept[0].pdfs), (None, None));
        assert_eq!(kept[0].id, "opus");
        assert!(!is_current(dir.path(), "claude") && !is_current(dir.path(), "other"));
        write(dir.path(), "claude", &kept).unwrap();
        assert!(is_current(dir.path(), "claude"));
    }

    #[test]
    fn a_backend_id_cannot_name_another_path() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", "../x", "a/b", "A", "a.b"] {
            assert!(write(dir.path(), bad, &[model("x")]).is_err(), "{bad}");
            assert_eq!(read(dir.path(), bad), None, "{bad}");
        }
    }

    /// Two callers that meet share one probe: the second takes the first's kept answer.
    #[test]
    fn concurrent_callers_share_one_probe() {
        let probes = Arc::new(Probes::default());
        let kept = Arc::new(Mutex::new(None::<u32>));
        let ran = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (probes, kept, ran) = (probes.clone(), kept.clone(), ran.clone());
                std::thread::spawn(move || {
                    let kept_for_reuse = kept.clone();
                    probes.run(
                        "claude",
                        move || *kept_for_reuse.lock().unwrap(),
                        || {
                            ran.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            *kept.lock().unwrap() = Some(7);
                            Ok::<u32, String>(7)
                        },
                    )
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), Ok(7));
        }
        assert_eq!(ran.load(Ordering::SeqCst), 1);
    }

    /// A probe that failed is not shared, even when an older list is kept: the waiting caller
    /// asks itself and gets its own answer (never the old list as a success).
    #[test]
    fn a_failed_probe_is_not_shared_and_the_old_list_is_not_its_answer() {
        let probes = Arc::new(Probes::default());
        let ran = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let (probes, ran) = (probes.clone(), ran.clone());
                std::thread::spawn(move || {
                    probes.run(
                        "claude",
                        // an older list is on disk
                        || Some(1u32),
                        || {
                            ran.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            Err::<u32, String>("failed".into())
                        },
                    )
                })
            })
            .collect();
        for t in threads {
            assert_eq!(t.join().unwrap(), Err("failed".to_string()));
        }
        assert_eq!(ran.load(Ordering::SeqCst), 2);
    }

    /// A probe of one program is not the answer of a caller that asks another (two windows with
    /// different binary overrides).
    #[test]
    fn a_probe_of_another_program_is_not_shared() {
        let probes = Probes::default();
        let seen = probes.finished.load(Ordering::SeqCst);
        assert_eq!(probes.run("/a/claude", || None, || Ok::<u32, ()>(1)), Ok(1));
        // a caller that began waiting before the first finished, for another program
        probes.finished.store(seen, Ordering::SeqCst);
        assert_eq!(
            probes.run("/b/claude", || Some(1), || Ok::<u32, ()>(2)),
            Ok(2)
        );
    }
}
