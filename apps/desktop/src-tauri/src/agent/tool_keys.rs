//! The keys of one chat (ADR 2026-12-02, decision D1): what Writer gives the processes it starts
//! for a chat so the socket can tell the chat's own tool calls from a forged chat id. A chat id is
//! written in the vault (`.writer/` chat files) and shown in the pane, so it is no authority on its
//! own; a call carries the id AND a key only the chat's processes were given.
//!
//! Two keys, one per route, so the app tells the route from the key and not from a flag the client
//! sets: a per-chat MCP server process gets one, the agent's own process (its shell) the other. The
//! shell's key opens the chat only while the MCP server is not connected
//! ([`crate::ipc::ChatHandle::shell_route_open`]). A server the app serves in-process (Claude's,
//! ADR 2026-12-15) has no key: its calls never reach the socket, the channel that carried them is
//! the chat.
//!
//! Where each key lives (never in the vault, a log or an argument list; ADR notes D1, D4, D5):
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

/// The keys of one process start of a chat.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolKeys {
    /// Given to the chat's MCP server process (its entry's environment); `None` when the server is
    /// served in-process, whose route needs no key.
    pub agent: Option<String>,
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
            agent: Some(random_key()),
            shell: random_key(),
        }
    }

    /// The shell's key alone, for a chat whose server is served in-process.
    pub fn shell_only() -> Self {
        ToolKeys {
            agent: None,
            shell: random_key(),
        }
    }

    /// The route `presented` opens, comparing both keys whatever the first says. No agent key
    /// opens nothing (never compared with an empty presented key).
    pub fn route_of(&self, presented: &str) -> Option<ToolRoute> {
        let agent = self
            .agent
            .as_deref()
            .is_some_and(|a| constant_time_eq(a, presented));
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
        let agent = k.agent.clone().unwrap();
        assert_eq!(agent.len(), 64);
        assert_ne!(agent, k.shell);
        assert_ne!(ToolKeys::random().agent, k.agent);
        assert!(!format!("{k:?}").contains(&agent));
    }

    #[test]
    fn a_key_opens_its_own_route_and_nothing_else() {
        let k = ToolKeys::random();
        let agent = k.agent.clone().unwrap();
        assert_eq!(k.route_of(&agent), Some(ToolRoute::Agent));
        assert_eq!(k.route_of(&k.shell), Some(ToolRoute::Shell));
        assert_eq!(k.route_of(""), None);
        assert_eq!(
            k.route_of(ToolKeys::random().agent.as_deref().unwrap()),
            None
        );
        assert_eq!(k.route_of(&agent[..63]), None);
    }

    /// ADR 2026-12-15: a chat whose server is in-process has the shell's key only, and no presented
    /// key (an empty one included) opens the Agent route over the socket.
    #[test]
    fn a_shell_only_chat_has_no_agent_route_over_the_socket() {
        let k = ToolKeys::shell_only();
        assert_eq!(k.agent, None);
        assert_eq!(k.route_of(&k.shell), Some(ToolRoute::Shell));
        assert_eq!(k.route_of(""), None);
        assert_eq!(
            k.route_of(ToolKeys::random().agent.as_deref().unwrap()),
            None
        );
    }
}
