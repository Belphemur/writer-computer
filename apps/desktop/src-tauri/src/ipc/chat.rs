//! A chat's live session as the socket sees it (`ipc::ChatHandle`), shared by the desktop's
//! `TauriIpcHost` and the headless `ServeHost`.

use crate::features::runtime::Features;
use std::path::PathBuf;
use std::sync::Arc;

/// A chat's live session as the socket sees it ([`crate::ipc::ChatHandle`]), asked for by a call when
/// it starts: what that call changes in the vault belongs to the turn that runs at that moment.
pub(crate) struct SessionChat {
    session: Arc<crate::agent::runner::Session>,
    turn: u64,
}

impl SessionChat {
    pub(crate) fn new(session: Arc<crate::agent::runner::Session>) -> SessionChat {
        SessionChat {
            turn: session.turn_of_call(),
            session,
        }
    }
}

/// The agent feature's session store for the host whose feature runtime is `features` (one
/// shared lookup for both `ipc::Host` implementations).
pub(crate) fn agent_sessions(
    features: Option<&Features>,
) -> Option<Arc<crate::agent::session::AgentSessions>> {
    crate::features::agent_sessions(features?)
}

/// The live chat `chat_id` of the agent feature's sessions (`None` when the feature is off or
/// the session ended): the one chat lookup both `ipc::Host` implementations use.
pub(crate) fn live_chat(
    features: Option<&Features>,
    chat_id: &str,
) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
    let session = agent_sessions(features)?
        .by_chat(chat_id)
        .filter(|s| s.is_live())?;
    Some(Arc::new(SessionChat::new(session)))
}

/// The live chat whose backend session is `session` (OpenCode's own id).
pub(crate) fn live_chat_for_session(
    features: Option<&Features>,
    session: &str,
) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
    let session = agent_sessions(features)?
        .by_backend_session(session)
        .filter(|s| s.is_live())?;
    Some(Arc::new(SessionChat::new(session)))
}

/// The Python feature's spawner on the host whose feature runtime is `features` (`None` while
/// the feature is not started: a run is refused, never unowned).
pub(crate) fn python_spawner(
    features: Option<&Features>,
) -> Option<crate::features::scope::Spawner> {
    crate::features::python_scope(features?).map(|scope| scope.spawner())
}

impl crate::ipc::ChatHandle for SessionChat {
    fn id(&self) -> String {
        self.session.chat_id.clone()
    }

    fn project(&self) -> PathBuf {
        self.session.project_dir().to_path_buf()
    }

    fn root(&self) -> PathBuf {
        let root = self.session.root_dir();
        root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
    }

    fn agent_results(&self, home: &std::path::Path) -> Option<PathBuf> {
        self.session.saved_results(home)
    }

    fn temp_root(&self) -> Option<crate::pysandbox::chat_tmp::TempRoot> {
        self.session.temp_root()
    }

    fn approve_run(&self, run: &crate::ipc::RunApproval) -> Result<crate::ipc::Approval, String> {
        self.session.approve_run_as(
            run.route,
            run.names,
            run.folders,
            run.online,
            run.digest,
            run.input.clone(),
            run.tool_call.clone(),
            std::time::Instant::now(),
            run.owner,
            run.info,
        )
    }

    fn ask_secrets(
        &self,
        rows: &[crate::ipc::SecretRow],
    ) -> Result<crate::ipc::CardWaiter, String> {
        self.session.ask_secrets(rows).map(|(_, waiter)| waiter)
    }

    fn wait_card(
        &self,
        card: &str,
        command: &str,
        tool_call: Option<String>,
    ) -> crate::ipc::CardWaiter {
        self.session.wait_card(card, command, tool_call)
    }

    fn note_run_lost(&self) {
        // only a note: it rides with the user's next message or the end of a turn, never starts
        // one (a Stop must stay stopped), and no send runs in a Drop on an async worker
        self.session.note_lost_run();
    }

    fn ledger(&self) -> Option<Box<dyn crate::vault_writes::Ledger>> {
        Some(Box::new(self.session.call_changes(self.turn)))
    }

    fn without_undo(&self, rels: &[String]) -> Vec<String> {
        self.session.without_undo(rels)
    }

    fn note_late(&self, text: String) {
        self.session.note_late(text);
    }

    fn begin_run(&self) -> Result<Option<crate::ipc::RunLease>, String> {
        self.session.begin_run().map(Some)
    }

    fn count_secret_prompt(&self) -> Result<(), String> {
        self.session.take_entry_prompt()
    }

    fn skill_chat_allowance(&self, key: &str) -> Option<crate::plugin_secrets::SkillRun> {
        self.session.skill_chat_allowance(key)
    }

    fn route_of_key(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
        self.session.tool_route(key)
    }

    fn shell_route_open(&self) -> bool {
        self.session.shell_route_open()
    }

    fn backend_pid(&self) -> Option<u32> {
        self.session.backend_pid()
    }

    fn agent_levels(&self) -> usize {
        self.session.agent_levels()
    }

    fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        self.session.serve_plugin_call(session, call, tool, digest)
    }

    fn plugin_call_ready<'a>(
        &'a self,
        session: &'a str,
        call: &'a str,
        presented: Option<(&'a str, &'a str)>,
    ) -> crate::ipc::BoxFuture<'a, ()> {
        self.session.plugin_call_ready(session, call, presented)
    }

    fn tools_starting(&self) -> bool {
        self.session.tools_starting()
    }
}
