//! What names the secret-entry window's plugin: read by `build.rs` (which makes a permission of
//! each command) and by `commands::secret_entry` (which serves them), so the two cannot differ.
//! No imports: `build.rs` includes this file with `#[path]`.

/// The plugin's name, as the capability's permissions spell it (`secret-entry:allow-info`).
pub const PLUGIN: &str = "secret-entry";

/// The commands of the plugin. Only `capabilities/secret-entry.json` grants them, to the windows
/// `secret-entry-*`; no other capability may list one.
#[cfg_attr(not(test), allow(dead_code))] // `build.rs` reads it
pub const COMMANDS: &[&str] = &[
    "info",
    "submit",
    "cancel",
    "export",
    "choose_file",
    "preview",
    "preview_send",
    "import",
];
