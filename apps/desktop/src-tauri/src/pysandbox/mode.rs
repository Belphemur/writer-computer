//! What this machine's sandbox can run, as one fact with its reason ([`Mode`]): what `host.info` and
//! Settings > Server say, what a refused online run says, and what a server tells the `writer`
//! commands of its agents (`settings_snapshot::HostFacts`), which run in the agents' confinement and
//! cannot find out themselves. The candidates and their checks are the runs' own (`policy`).

use super::policy::{candidates, Sandbox};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What a script can do here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "runs", content = "why")]
pub enum Mode {
    Online,
    /// The sandbox in force cannot keep an online script from this machine's own services
    /// (`Sandbox::online`). The reason is why the better one does not work.
    OfflineOnly(String),
    /// No sandbox: no script runs.
    Nothing(String),
}

impl Mode {
    /// Said of a server (`host.info`, Settings > Server).
    pub fn label(&self) -> String {
        match self {
            Self::Online => "online and offline".into(),
            Self::OfflineOnly(why) => format!("offline only: {why}"),
            Self::Nothing(why) => format!("not available: {why}"),
        }
    }
}

/// How long an answer other than [`Mode::Online`] is kept: the person may have changed the machine.
const KEPT: Duration = Duration::from_secs(30);

/// This machine's [`Mode`]; in a `writer` of a server's agent, the server's.
pub fn mode() -> Mode {
    if let Some(told) = crate::settings_snapshot::python() {
        return told;
    }
    static KNOWN: std::sync::Mutex<Option<(Instant, Mode)>> = std::sync::Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, mode)) = &*known {
        if *mode == Mode::Online || at.elapsed() < KEPT {
            return mode.clone();
        }
    }
    let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
    let place = Place::here();
    let mode = of(candidates(crate::platform::Os::current(), &find), &place);
    *known = Some((Instant::now(), mode.clone()));
    mode
}

/// [`mode`] of a server whose settings are in `data_dir`, for the person: with no program to run a
/// script with, no sandbox helps.
pub fn mode_of_host(data_dir: &Path) -> Mode {
    let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
    match super::runtime_found(&super::settings_from_config(data_dir), &find) {
        true => mode(),
        false => Mode::Nothing("neither uv nor Python is installed".into()),
    }
}

fn of(candidates: Vec<Box<dyn Sandbox>>, place: &Place) -> Mode {
    let mut why = None;
    for sandbox in candidates {
        match sandbox.check() {
            Ok(()) if sandbox.online() => return Mode::Online,
            Ok(()) => {
                let why = why.unwrap_or_else(|| "bubblewrap is not installed".into());
                return Mode::OfflineOnly(why);
            }
            Err(raw) => {
                log::warn!("the {} sandbox does not work here: {raw}", sandbox.name());
                why.get_or_insert_with(|| place.explain(&raw));
            }
        }
    }
    Mode::Nothing(why.unwrap_or_else(|| "no sandbox was found".into()))
}

/// What about this machine explains a sandbox that does not start.
#[derive(Debug, Default)]
struct Place {
    container: bool,
    /// The AppArmor profile this process runs under.
    profile: String,
    /// Ubuntu's `kernel.apparmor_restrict_unprivileged_userns`.
    restricted: bool,
}

impl Place {
    fn here() -> Self {
        let text = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        let exists = |p: &str| PathBuf::from(p).exists();
        Self {
            container: exists("/.dockerenv") || exists("/run/.containerenv"),
            profile: text("/proc/self/attr/current").trim().to_string(),
            restricted: text("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").trim()
                == "1",
        }
    }

    /// The one line for the person, from what bubblewrap said (`raw`, its last line): what stops it
    /// and, in a container, the option it was started without.
    fn explain(&self, raw: &str) -> String {
        if self.container && raw.contains("namespace") {
            "Docker blocks the sandbox; start the container with --security-opt seccomp=<Writer's seccomp.json>".into()
        } else if self.container && raw.contains("mount proc") {
            "Docker hides /proc; start the container with --security-opt systempaths=unconfined"
                .into()
        } else if self.container && self.profile.starts_with("docker-") {
            "Docker's AppArmor profile blocks the sandbox; start the container with --security-opt apparmor=unconfined".into()
        } else if self.restricted {
            "this computer's AppArmor blocks the sandbox (kernel.apparmor_restrict_unprivileged_userns)".into()
        } else {
            raw.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::policy::{Policy, Wrapped};
    use super::*;
    use std::ffi::OsString;

    struct Fake {
        works: Result<(), &'static str>,
        online: bool,
    }

    impl Sandbox for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn check(&self) -> Result<(), String> {
            self.works.map_err(String::from)
        }
        fn wrap(&self, _: &Policy, _: &Path, _: &[OsString]) -> Result<Wrapped, String> {
            Err("not run here".into())
        }
        fn online(&self) -> bool {
            self.online
        }
    }

    fn mode_of(fakes: &[(Result<(), &'static str>, bool)], place: &Place) -> Mode {
        let boxed = |(works, online): &(Result<(), &'static str>, bool)| {
            let (works, online) = (*works, *online);
            Box::new(Fake { works, online }) as Box<dyn Sandbox>
        };
        of(fakes.iter().map(boxed).collect(), place)
    }

    #[test]
    fn the_first_sandbox_that_works_decides_and_the_first_failure_is_the_reason() {
        let here = Place::default();
        assert_eq!(
            mode_of(&[(Ok(()), true), (Ok(()), false)], &here),
            Mode::Online
        );
        assert_eq!(
            mode_of(&[(Err("broken"), true), (Ok(()), false)], &here),
            Mode::OfflineOnly("broken".into())
        );
        assert_eq!(
            mode_of(&[(Ok(()), false)], &here),
            Mode::OfflineOnly("bubblewrap is not installed".into())
        );
        assert_eq!(
            mode_of(&[(Err("broken"), true), (Err("old kernel"), false)], &here),
            Mode::Nothing("broken".into())
        );
        assert!(matches!(mode_of(&[], &here), Mode::Nothing(_)));
    }

    /// What bubblewrap 0.11 said in Writer's image, measured with each option of `docker run` left
    /// out in turn; the AppArmor ones are the profile's own words for a refused mount.
    #[test]
    fn a_container_started_without_an_option_is_told_which() {
        let docker = |profile: &str, restricted| Place {
            container: true,
            profile: profile.into(),
            restricted,
        };
        let namespace = "bwrap: No permissions to create a new namespace, likely because the kernel does not allow non-privileged user namespaces.";
        let proc = "bwrap: Can't mount proc on /newroot/proc: Operation not permitted";
        let mount = "bwrap: Failed to make / slave: Permission denied";
        for (place, raw, option) in [
            (
                docker("docker-default (enforce)", false),
                namespace,
                "seccomp=",
            ),
            (docker("", false), proc, "systempaths=unconfined"),
            (
                docker("docker-default (enforce)", true),
                mount,
                "apparmor=unconfined",
            ),
            (
                docker("unconfined", true),
                mount,
                "apparmor_restrict_unprivileged_userns",
            ),
        ] {
            let said = place.explain(raw);
            assert!(said.contains(option), "{raw}: {said}");
        }
        // a computer of its own is told nothing of Docker
        assert_eq!(Place::default().explain(proc), proc);
    }

    #[test]
    fn a_mode_survives_the_servers_copy_of_its_settings() {
        for mode in [
            Mode::Online,
            Mode::OfflineOnly("x".into()),
            Mode::Nothing("y".into()),
        ] {
            let text = serde_json::to_string(&mode).unwrap();
            assert_eq!(serde_json::from_str::<Mode>(&text).unwrap(), mode, "{text}");
        }
    }
}
