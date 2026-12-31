//! The CLI-to-app channel (ADR 2026-11-18 "let the writer CLI talk to the running app over a
//! local, authenticated socket"; spec `SPECs/writer-cli-spec.md` "Talking to the running app").
//!
//! Tauri-free, like `index/` and `cli/`: the app's glue is `commands/ipc.rs` (the `Host`
//! implementation over windows and features, start and stop) and the web half is
//! `src/lib/ipc-requests.ts`.
//!
//! * `protocol.rs` — the length-prefixed MessagePack frames, the error codes, the 1 MiB payload and
//!   5 s limits
//! * `endpoint.rs` / `windows.rs` — the owner-only socket or pipe and the per-launch token
//! * `registry.rs` / `commands.rs` — the allowlist of commands; features extend it through
//!   `Feature::ipc_commands`
//! * `server.rs` — the accept loop and the guards a request meets
//! * `client.rs` — the blocking client of the `writer` CLI
//! * `host.rs` — the port to the running app
//! * `card_wait.rs` — a call that opens a Writer card waits for the user's answer (async, bounded)
//! * `render.rs` — the image commands of the features whose files the window draws (`preview`,
//!   `export`)
//! * `peer.rs` — who is on the other end: the process tree a chat-bound call must come from
//! * `bridge.rs` — asking a window's web half and waiting for its answer

pub mod bridge;
pub mod call_digest;
pub mod card_wait;
pub(crate) mod chat;
pub mod client;
pub mod commands;
pub mod endpoint;
pub mod host;
pub mod peer;
pub mod protocol;
pub mod registry;
pub mod render;
pub mod secret_request;
pub mod server;
#[cfg(windows)]
mod windows;

#[cfg(test)]
pub(crate) mod render_testkit;
#[cfg(test)]
mod route_tests;
#[cfg(test)]
mod tests;

/// The envelope routing field with the backend's session id (OpenCode's plugin tool), in place of
/// `chat` (ADR 2026-12-20: reserved keys live in `Routing`, never in a command's arguments).
#[cfg(test)]
pub const SESSION_ARG: &str = "session";
/// The envelope routing field with the chat's capability key (ADR 2026-12-02, decision D1): the
/// secret Writer gave the process it started for that chat. [`Call::chat`] serves a chat-bound call
/// only when the chat and the key match, so a chat id read from the vault's files is no authority.
#[cfg(test)]
pub const CHAT_KEY_ARG: &str = "chat_key";
/// The envelope routing field with the id of the plugin tool call that makes the request (ADR
/// 2026-12-02 D6): with `session` it must name a `writer_<tool>` part the app's own OpenCode event
/// stream shows running for that session, and it is served once.
#[cfg(test)]
pub const CALL_ARG: &str = "call";

/// The one answer for a chat-bound call that cannot be tied to a live chat, and the one place it
/// is logged: `why` is a class (never an id, a key or a call; SPECs/local-logging-spec.md "IPC"),
/// so the client is told the same words whatever failed while the log says which check did.
pub(crate) fn no_running_agent(why: &'static str) -> String {
    log::warn!(target: "ipc", "chat-bound call refused: {why}");
    "this chat has no running agent".into()
}
pub use card_wait::{
    finish_later, late_run_note, Budget, CardAnswer, CardWaiter, LateRun, LateWhy, Waited,
    CARD_COMMAND_TIMEOUT, CARD_EXPIRED_TEXT, CARD_HELD_TEXT, CARD_WAIT, CHAT_ENDED_TEXT, LATE_WAIT,
    NO_CARDS_TEXT, STOPPED_TEXT,
};
pub use host::{Approval, BoxFuture, ChatHandle, Host, RunApproval, RunLease, ToolRoute};
pub use protocol::{ErrorCode, IpcError};
pub use registry::{
    boxed, identity, Adapted, Call, CommandDescriptor, Ctx, Endpoint, InAppCaller, IpcCommand,
    Origin, Registry, Routed, Rpc, ToolBinding, VaultRule,
};
pub use secret_request::SecretRow;
