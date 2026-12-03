//! The keys of one chat (ADR 2026-12-02, decision D1): what Writer gives the processes it starts
//! for a chat so the socket can tell the chat's own tool calls from a forged chat id. A chat id is
//! written in the vault (`.writer/` chat files) and shown in the pane, so it is no authority on its
//! own; a call carries the id AND a key only the chat's processes were given.
//!
//! Two keys, one per route, so the app tells the route from the key and not from a flag the client
//! sets: the MCP server of the chat gets one, the agent's own process (its shell) the other. The
//! shell's key opens the chat only while the MCP server is not connected
//! ([`crate::ipc::ChatHandle::shell_route_open`]).
//!
//! Where each key lives (never in the vault, a log or an argument list; ADR notes D1, D4, D5):
//! - Claude's `agent` key: in memory here and in the server entry's `env`, which reaches Claude in
//!   a private config file (`mcp_wiring::private_dir`, 0600 in a 0700 folder, deleted at `init`).
//! - Claude's `shell` key: in memory here and in Claude's own environment, which its shell inherits.
//! - OpenCode's one key: in memory (`OpencodeServer`) and in a 0600 `tool-key` file in the plugin's
//!   folder, read by the plugin when it loads; in no environment.
//!
//! The agent's own shell can read its environment, so a key defends against a forged chat id from
//! the vault's content, and a call must also come from the right process (`ipc::peer`: the
//! chat's own process tree). A call by the shell's key is never covered by a standing approval.

use crate::ipc::ToolRoute;

/// A random key: two UUIDs' worth of randomness, as hex.
pub fn random_key() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// `a == b` in time that does not depend on where they differ (lengths are not secret here).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The two keys of one process start of a chat.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolKeys {
    /// Given to the chat's MCP server (its entry's environment).
    pub agent: String,
    /// Given to the agent's own process, which its shell inherits.
    pub shell: String,
}

// never printed, whatever a derive or a log would do
impl std::fmt::Debug for ToolKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ToolKeys(..)")
    }
}

impl ToolKeys {
    pub fn random() -> Self {
        ToolKeys {
            agent: random_key(),
            shell: random_key(),
        }
    }

    /// The route `presented` opens, comparing both keys whatever the first says.
    pub fn route_of(&self, presented: &str) -> Option<ToolRoute> {
        let agent = constant_time_eq(&self.agent, presented);
        let shell = constant_time_eq(&self.shell, presented);
        match (agent, shell) {
            (true, _) => Some(ToolRoute::Agent),
            (_, true) => Some(ToolRoute::Shell),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_long_distinct_and_never_printed() {
        let k = ToolKeys::random();
        assert_eq!(k.agent.len(), 64);
        assert_ne!(k.agent, k.shell);
        assert_ne!(ToolKeys::random().agent, k.agent);
        assert!(!format!("{k:?}").contains(&k.agent));
    }

    #[test]
    fn a_key_opens_its_own_route_and_nothing_else() {
        let k = ToolKeys::random();
        assert_eq!(k.route_of(&k.agent), Some(ToolRoute::Agent));
        assert_eq!(k.route_of(&k.shell), Some(ToolRoute::Shell));
        assert_eq!(k.route_of(""), None);
        assert_eq!(k.route_of(&ToolKeys::random().agent), None);
        assert_eq!(k.route_of(&k.agent[..63]), None);
    }
}
