//! Test doubles for a run in the app: a sandbox that runs the program as it is, an engine over a
//! "python" that is `sh`, and a Keychain in memory. Shared by the Python feature's socket tests
//! and the Skills feature's `skill_run` tests, so a run is faked one way.

use super::{Engine, Policy, Sandbox, Settings, Wrapped};
use crate::plugin_secrets::SecretBackend;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct Keychain {
    pub doc: Arc<Mutex<Option<String>>>,
    pub fail: Arc<Mutex<bool>>,
}

impl SecretBackend for Keychain {
    fn get(&self, _: &str) -> Result<Option<String>, String> {
        if *self.fail.lock().unwrap() {
            return Err("keychain locked".into());
        }
        Ok(self.doc.lock().unwrap().clone())
    }
    fn set(&self, _: &str, v: &str) -> Result<(), String> {
        if *self.fail.lock().unwrap() {
            return Err("keychain locked".into());
        }
        *self.doc.lock().unwrap() = Some(v.to_string());
        Ok(())
    }
}

/// Runs the program as it is: the engine's own policy is tested in `pysandbox`.
pub struct Passthrough;

impl Sandbox for Passthrough {
    fn name(&self) -> &'static str {
        "passthrough"
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        Ok(Wrapped {
            program: program.to_path_buf(),
            args: args.to_vec(),
            confine: None,
        })
    }
}

/// An engine over a "python" that runs its script with `sh`, so a test script is shell.
pub fn fake_engine(dir: &Path, network: bool) -> Arc<Engine> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir.join("tools/bin")).unwrap();
    let py = dir.join("tools/bin/python3");
    std::fs::write(
        &py,
        "#!/bin/sh\nfor a; do last=$a; done\nexec /bin/sh \"$last\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    Arc::new(Engine {
        os: crate::platform::Os::MacOs,
        data_dir: data.canonicalize().unwrap(),
        settings: Settings {
            binary: None,
            network,
        },
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        find: Arc::new(move |n: &str| (n == "python3").then(|| py.clone())),
        sandbox: Box::new(Passthrough),
    })
}
