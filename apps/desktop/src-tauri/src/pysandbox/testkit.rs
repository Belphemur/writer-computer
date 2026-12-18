//! Test doubles for a run in the app: a sandbox that runs the program as it is, an engine over a
//! "python" that is `sh`, and a Keychain in memory. Shared by the Python feature's socket tests
//! and the Skills feature's `skill_run` tests, so a run is faked one way.

use super::{Engine, Policy, Sandbox, Settings, Wrapped};
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

// the Python tests' keychain: in memory, with a switch that fails it
pub(crate) use crate::plugin_secrets::Flaky as Keychain;

/// Runs the program as it is: the engine's own policy is tested in `pysandbox`.
pub struct Passthrough;

impl Sandbox for Passthrough {
    fn name(&self) -> &'static str {
        "passthrough"
    }
    fn ends_descendants(&self) -> bool {
        true
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        Ok(Wrapped {
            program: program.to_path_buf(),
            args: args.to_vec(),
            confine: None,
            seccomp: None,
        })
    }
}

/// An engine over a "python" that runs its script with `sh`, with the script's arguments, so a
/// test script is shell.
pub fn fake_engine(dir: &Path, network: bool) -> Arc<Engine> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir.join("tools/bin")).unwrap();
    let py = dir.join("tools/bin/python3");
    std::fs::write(
        &py,
        // python's own flags, then the script, then its arguments (`run.rs`): run the script
        // with `sh` and hand it the arguments, so a test sees what a real run gets; `-c pass`
        // is the interpreter's start check (`toolchain::interpreter_runs`)
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -X) shift 2;; -c) exit 0;; -*) shift;; *) break;; esac; done\ns=$1; shift\nexec /bin/sh \"$s\" \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    Arc::new(Engine {
        os: crate::platform::Os::MacOs,
        data_dir: data.canonicalize().unwrap(),
        home: None,
        settings: Settings {
            binary: None,
            network,
        },
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        find: Arc::new(move |n: &str| (n == "python3").then(|| py.clone())),
        sandbox: Box::new(Passthrough),
    })
}
