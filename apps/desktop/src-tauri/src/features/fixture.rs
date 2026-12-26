//! Test-only fixture feature: proves registration, enablement, the ACL contract and the plain
//! function path without shipping a no-op feature. Its data lives in
//! `tests/fixtures/features/fixture-hello/` so `build.rs` (which scans `src/features/*/`) never
//! turns it into a real plugin.

use super::{Feature, InvokeHandler, TauriFeature};
use crate::ipc::{
    boxed, Adapted, BoxFuture, Call, CommandDescriptor, IpcCommand, IpcError, Rpc, VaultRule,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tauri::Runtime;

pub const MANIFEST: &str = include_str!("../../tests/fixtures/features/fixture-hello/feature.json");
pub const SETTINGS: &str =
    include_str!("../../tests/fixtures/features/fixture-hello/settings.schema.json");

pub fn greeting(name: &str) -> String {
    format!("hello {name}")
}

#[tauri::command]
pub async fn hello_greet(name: String) -> Result<String, String> {
    Ok(greeting(&name))
}

#[tauri::command]
pub async fn hello_shout(name: String) -> Result<String, String> {
    Ok(greeting(&name).to_uppercase())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GreetArgs {
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GreetReply {
    pub greeting: String,
}

pub struct GreetRpc;

impl Rpc for GreetRpc {
    type Args = GreetArgs;
    type Reply = GreetReply;

    fn name(&self) -> &'static str {
        "fixture-hello:greet"
    }

    fn call(
        &self,
        _call: Call,
        args: GreetArgs,
    ) -> BoxFuture<'static, Result<GreetReply, IpcError>> {
        boxed(async move {
            Ok(GreetReply {
                greeting: greeting(&args.name),
            })
        })
    }
}

static GREET_RPC: Adapted<GreetRpc> = Adapted::new(
    GreetRpc,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: Duration::from_secs(5),
        feature: Some("fixture-hello"),
        tools: &[],
    },
);

pub static IPC_COMMANDS: &[IpcCommand] = &[IpcCommand {
    endpoint: &GREET_RPC,
}];

pub fn handler<R: Runtime>() -> InvokeHandler<R> {
    Box::new(tauri::generate_handler![hello_greet, hello_shout])
}

pub struct FixtureHello;

impl Feature for FixtureHello {
    fn manifest_source(&self) -> &'static str {
        MANIFEST
    }
    fn settings_source(&self) -> Option<&'static str> {
        Some(SETTINGS)
    }
    fn ipc_commands(&self) -> &'static [IpcCommand] {
        IPC_COMMANDS
    }
}

impl<R: Runtime> TauriFeature<R> for FixtureHello {
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(handler::<R>())
    }
}

/// A default-off host feature (not hostOnly): the lifecycle cycle test flips its switch on.
pub const OFF_MANIFEST: &str = r#"{
  "id": "fixture-off",
  "name": "Fixture off",
  "version": "0.0.0",
  "description": "Test-only default-off feature. Never shipped.",
  "enabledByDefault": false,
  "host": true,
  "spawnsAgentChildren": false
}"#;

pub struct FixtureOff;

impl Feature for FixtureOff {
    fn manifest_source(&self) -> &'static str {
        OFF_MANIFEST
    }
}

/// A host-only feature with a settings fragment: the desktop plan and schema exclude it, the
/// host view includes both.
pub const HOST_ONLY_MANIFEST: &str = r#"{
  "id": "fixture-host-only",
  "name": "Fixture host only",
  "version": "0.0.0",
  "description": "Test-only host-only feature. Never shipped.",
  "enabledByDefault": true,
  "host": true,
  "spawnsAgentChildren": false,
  "hostOnly": true,
  "contributes": {
    "secrets": [
      {
        "key": "features.fixture-host-only.token",
        "label": "Fixture host token",
        "description": "Test-only secret declared by the fixture host-only feature."
      }
    ]
  }
}"#;

pub const HOST_ONLY_SETTINGS: &str = r#"{"settings":[{"key":"fixture-host-only.mode","label":"Fixture host-only mode","description":"Test-only host-only setting.","category":"Fixture","type":"string","scope":"global","default":"off"}]}"#;

pub struct FixtureHostOnly;

impl Feature for FixtureHostOnly {
    fn manifest_source(&self) -> &'static str {
        HOST_ONLY_MANIFEST
    }
    fn settings_source(&self) -> Option<&'static str> {
        Some(HOST_ONLY_SETTINGS)
    }
}

/// A `host: true` child of a parent without `host`: the host must not run it (a child is live
/// only while its parent is, and its parent never runs there).
pub const HOST_CHILD_MANIFEST: &str = r#"{
  "id": "fixture-host-child",
  "name": "Fixture host child",
  "version": "0.0.0",
  "description": "Test-only host child behind a non-host parent. Never shipped.",
  "enabledByDefault": true,
  "host": true,
  "spawnsAgentChildren": false,
  "parent": "fixture-hello"
}"#;

pub struct FixtureHostChild;

impl Feature for FixtureHostChild {
    fn manifest_source(&self) -> &'static str {
        HOST_CHILD_MANIFEST
    }
}

/// A `hostOnly` parent and a desktop-visible child of it: the child must not load on the desktop
/// either (its parent never does), matching the TS `desktopManifests` filter.
pub const HOST_ONLY_PARENT_MANIFEST: &str = r#"{
  "id": "fixture-host-only-parent",
  "name": "Fixture host only parent",
  "version": "0.0.0",
  "description": "Test-only host-only parent. Never shipped.",
  "enabledByDefault": true,
  "host": true,
  "spawnsAgentChildren": false,
  "hostOnly": true
}"#;

pub struct FixtureHostOnlyParent;

impl Feature for FixtureHostOnlyParent {
    fn manifest_source(&self) -> &'static str {
        HOST_ONLY_PARENT_MANIFEST
    }
}

pub const DESKTOP_CHILD_OF_HOST_ONLY_MANIFEST: &str = r#"{
  "id": "fixture-desktop-child",
  "name": "Fixture desktop child",
  "version": "0.0.0",
  "description": "Test-only desktop child of a host-only parent. Never shipped.",
  "enabledByDefault": true,
  "parent": "fixture-host-only-parent"
}"#;

pub const DESKTOP_CHILD_SETTINGS: &str = r#"{"settings":[{"key":"fixture-desktop-child.mode","label":"Fixture desktop child mode","description":"Test-only child setting.","category":"Fixture","type":"string","scope":"global","default":"off"}]}"#;

pub struct FixtureDesktopChild;

impl Feature for FixtureDesktopChild {
    fn manifest_source(&self) -> &'static str {
        DESKTOP_CHILD_OF_HOST_ONLY_MANIFEST
    }
    fn settings_source(&self) -> Option<&'static str> {
        Some(DESKTOP_CHILD_SETTINGS)
    }
}

pub fn registry() -> Vec<&'static dyn Feature> {
    vec![&FixtureHello, &FixtureOff]
}
