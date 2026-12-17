//! The kind of a tool call: the web's vocabulary (`features/agent/web/lib/tool-kinds.ts`, the list
//! `shared/agent-tools/kinds.json`), shared by every backend's tool table (`agent::tool_table`) and
//! by each command of Writer's registry (`cli::registry::Row`). Neutral and Tauri-free, so neither
//! of them depends on the other for it.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Execute,
    Edit,
    Read,
    Search,
    Fetch,
    Agent,
    Advise,
    Other,
}
