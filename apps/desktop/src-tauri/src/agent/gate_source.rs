//! What the shell gate reads about the machine at each call (`shell_gate::GateSource`), from the
//! disk and the global settings: the skill folders Writer lists (with the links `.claude/skills`
//! and `.agents/skills` give them), the app data folder, the home and the network setting of the
//! Python sandbox. Tauri-free, so the app (Claude's hook) and the `writer` process (OpenCode's
//! plugin asks `writer shell_gate`) answer the gate alike. Nothing is kept: a skill switched on or
//! off is seen at once.

use super::shell_gate::{GateData, GateSource, Redirect, SkillFolder};
use crate::features::{self, HostKind};
use std::path::{Path, PathBuf};

/// The gate's facts over the app data folder `data_dir` (`None`: no settings, no data folder).
#[derive(Debug, Clone, Default)]
pub struct DiskGateSource {
    pub data_dir: Option<PathBuf>,
    /// Host mode: the host spawn identity; the gate resolves the child's `HOME` to
    /// `/data/agents/home` and knows the launcher in the agents' shared folder (SPECs/server-mode-spec.md §5.4).
    pub host_identity: Option<crate::spawn_identity::SpawnIdentity>,
    /// Host mode: protect the whole `data_dir` as a protected path, read-only commands
    /// included. Set on every host `ServeHost` (container and bare machine alike).
    pub protect_data_dir: bool,
}

impl DiskGateSource {
    pub fn for_host(identity: crate::spawn_identity::SpawnIdentity) -> Self {
        Self {
            data_dir: Some(identity.data_dir.clone()),
            host_identity: Some(identity),
            protect_data_dir: true,
        }
    }

    /// The gate of a host's chats, in the host itself and in a child of it: [`Self::for_host`] with
    /// an identity, else [`Self::for_bare_host`].
    pub fn of_the_host(
        identity: Option<crate::spawn_identity::SpawnIdentity>,
        data_dir: PathBuf,
    ) -> Self {
        match identity {
            Some(identity) => Self::for_host(identity),
            None => Self::for_bare_host(data_dir),
        }
    }

    /// A bare-machine host (`ServeHost` with no spawn identity): the data dir is still the
    /// protected host path, while HOME and the launcher stay the desktop's.
    pub fn for_bare_host(data_dir: PathBuf) -> Self {
        Self {
            data_dir: Some(data_dir),
            host_identity: None,
            protect_data_dir: true,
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
        let protected_data_dir = self.protect_data_dir;
        let network_on = data_dir.as_deref().is_some_and(|d| {
            crate::pysandbox::app_run::online_refusal(
                crate::pysandbox::settings_from_config(d).network,
            )
            .is_none()
        });
        // where the tool that runs a skill's script is not served, the script is a command like any
        // other, never one the agent is sent to a missing tool for
        let scripts_run = crate::pysandbox::on_host::refusal(data_dir.as_deref()).is_none();
        let served = scripts_run
            && crate::cli::registry::find(Redirect::SkillRun.tool()).is_some_and(|tool| {
                tool.feature.is_none_or(|id| {
                    features::cli_off(data_dir.as_deref(), id, HostKind::running()).is_none()
                })
            });
        let listed = if served {
            let switches = crate::skills_state::read_switches(root, data_dir.as_deref());
            let projects: Vec<String> = super::project::list(root, false)
                .map(|v| v.into_iter().map(|p| p.info.path).collect())
                .unwrap_or_default();
            super::skills::inventory(root, &projects, home.as_deref(), None, &switches)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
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
        let gateway_command_approvals = protected_data_dir
            && data_dir.as_deref().is_some_and(|dir| {
                crate::config::read_global_bool(dir, crate::settings_snapshot::COMMAND_APPROVALS)
                    .unwrap_or(false)
            });
        GateData {
            data_dir,
            home,
            skills,
            network_on,
            protected_data_dir,
            launcher_dir: self
                .host_identity
                .as_ref()
                .map(|i| super::cli_launcher::folder(Some(i), &i.data_dir)),
            gateway_command_approvals,
            policy: crate::agent::shell_gate::ShellPolicy::Normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::shell_gate::GateSource;

    /// The agent is never sent to `skill_run` where Writer does not serve it: on a server whose
    /// scripts would be another user's, and with the feature switched off.
    #[test]
    fn no_skill_is_named_where_skill_run_is_not_served() {
        let (data, vault) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let root = vault.path().canonicalize().unwrap();
        let skill = root.join(".agents/skills/x");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: x\ndescription: Does x.\n---\n",
        )
        .unwrap();
        std::fs::write(skill.join("scripts/run.py"), "print(1)\n").unwrap();
        let source = DiskGateSource::for_bare_host(data.path().to_path_buf());
        let named = || {
            let mut dirs = source.data(&root).skills.into_iter().map(|s| s.dir);
            dirs.any(|d| d == skill)
        };
        assert!(named());
        {
            let _host = crate::features::HostGuard::host();
            assert!(named(), "a server serves it");
            let mut other = crate::spawn_identity::SpawnIdentity::for_host_data_dir(data.path());
            other.uid = u32::MAX;
            crate::pysandbox::on_host::note(data.path(), Some(&other));
            assert!(!named());
            crate::pysandbox::on_host::note(data.path(), None);
            assert!(named());
        }
        std::fs::write(
            data.path().join("config"),
            "features.skills.enabled = false\n",
        )
        .unwrap();
        assert!(!named());
    }

    /// The launcher a host's gate trusts is the one its chats are given, in the folder the agents
    /// cannot write, not the folder of their own programs.
    #[test]
    fn a_hosts_gate_knows_the_launcher_its_chats_are_given() {
        use crate::spawn_identity::tests_support::identity_for_current_user;
        let dir = tempfile::tempdir().unwrap();
        let id = identity_for_current_user(&dir.path().join("writer"));
        let given = crate::agent::cli_launcher::dir_for(Some(&id), &id.data_dir);
        let got = DiskGateSource::for_host(id.clone()).data(dir.path());
        assert!(given.is_some());
        assert_eq!(got.launcher_dir, given);
        assert_ne!(got.launcher_dir, Some(id.bin_dir));
    }

    #[test]
    fn desktop_disk_source_leaves_the_data_dir_unprotected() {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let source = DiskGateSource {
            data_dir: Some(data.path().to_path_buf()),
            host_identity: None,
            protect_data_dir: false,
        };
        let got = source.data(&root);
        assert!(!got.protected_data_dir);
        assert!(got.launcher_dir.is_none());
        assert_eq!(got.data_dir.as_deref(), Some(data.path()));
    }
}
