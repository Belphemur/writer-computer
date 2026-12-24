//! What the shell gate reads about the machine at each call (`shell_gate::GateSource`), from the
//! disk and the global settings: the skill folders Writer lists (with the links `.claude/skills`
//! and `.agents/skills` give them), the app data folder, the home and the network setting of the
//! Python sandbox. Tauri-free, so the app (Claude's hook) and the `writer` process (OpenCode's
//! plugin asks `writer shell_gate`) answer the gate alike. Nothing is kept: a skill switched on or
//! off is seen at once.

use super::shell_gate::{GateData, GateSource, SkillFolder};
use std::path::{Path, PathBuf};

/// The gate's facts over the app data folder `data_dir` (`None`: no settings, no data folder).
#[derive(Debug, Clone, Default)]
pub struct DiskGateSource {
    pub data_dir: Option<PathBuf>,
    /// Host mode: the host spawn identity; the gate protects its whole data dir and resolves the
    /// child's `HOME` to `/data/agents/home` (SPECs/server-mode-spec.md §5.4).
    pub host_identity: Option<crate::spawn_identity::SpawnIdentity>,
}

impl DiskGateSource {
    pub fn for_host(identity: crate::spawn_identity::SpawnIdentity) -> Self {
        Self {
            data_dir: Some(identity.data_dir.clone()),
            host_identity: Some(identity),
        }
    }
}

impl GateSource for DiskGateSource {
    fn data(&self, root: &Path) -> GateData {
        let data_dir = self
            .host_identity
            .as_ref()
            .map(|i| i.data_dir.clone())
            .or_else(|| self.data_dir.clone());
        let home = self
            .host_identity
            .as_ref()
            .map(|i| Some(i.home.clone()))
            .unwrap_or_else(crate::plugin_env::home_dir);
        let protected_data_dir = self.host_identity.is_some();
        let network_on = data_dir.as_deref().is_some_and(|d| {
            crate::pysandbox::app_run::online_refusal(
                crate::pysandbox::settings_from_config(d).network,
            )
            .is_none()
        });
        let switches = crate::skills_state::read_switches(root, data_dir.as_deref());
        let projects: Vec<String> = super::project::list(root, false)
            .map(|v| v.into_iter().map(|p| p.info.path).collect())
            .unwrap_or_default();
        let listed = super::skills::inventory(root, &projects, home.as_deref(), None, &switches)
            .unwrap_or_default();
        let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let skills = listed
            .into_iter()
            .map(|s| {
                let dir = if Path::new(&s.dir).is_absolute() {
                    PathBuf::from(&s.dir)
                } else {
                    canon.join(&s.dir)
                };
                // the other places a skill of this name is reached by (a link in the other folder)
                let links = [".claude/skills", ".agents/skills"]
                    .iter()
                    .map(|f| canon.join(f).join(&s.name))
                    .filter(|l| *l != dir)
                    .collect();
                let md = dir.join("SKILL.md");
                // a regular, small file only (a FIFO would wait for a writer)
                let online = std::fs::metadata(&md)
                    .is_ok_and(|m| m.is_file() && m.len() <= crate::skills_run::MAX_SCRIPT_BYTES)
                    && std::fs::read_to_string(&md)
                        .is_ok_and(|text| crate::skills_run::skill_declares_online(&s.name, &text));
                SkillFolder {
                    dir,
                    links,
                    place: s.project.clone().unwrap_or_else(|| s.scope.to_string()),
                    online,
                    folders: s.folders.clone(),
                }
            })
            .collect();
        GateData {
            data_dir,
            home,
            skills,
            network_on,
            protected_data_dir,
            agent_bin_dir: self
                .host_identity
                .as_ref()
                .map(|identity| identity.bin_dir.clone()),
        }
    }
}
