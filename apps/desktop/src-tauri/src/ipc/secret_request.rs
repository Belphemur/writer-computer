//! The row of a request card for secrets, in a module of its own so the socket's handlers and the
//! agent's session share it without the one depending on the other (`agent::events` re-exports it
//! for the generated TypeScript bindings).

use serde::{Deserialize, Serialize};

/// One secret a request card asks for: a name, the agent's own reason and hint, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SecretRow {
    pub name: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// A secret of this name is already stored: the row offers to grant or replace it.
    pub exists: bool,
    /// The agent asks to replace the value of a secret it is already granted in this chat's
    /// project: the row offers Replace… only (no Grant), and the answer says "updated".
    pub update: bool,
}
