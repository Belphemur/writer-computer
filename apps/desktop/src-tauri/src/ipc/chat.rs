//! A chat's live session as the socket sees it (`ipc::ChatHandle`), shared by the desktop's
//! `TauriIpcHost` and the headless `ServeHost`.

use std::path::PathBuf;
use std::sync::Arc;

/// A chat's live session as the socket sees it ([`crate::ipc::ChatHandle`]).
pub(crate) struct SessionChat(pub(crate) Arc<crate::agent::runner::Session>);

impl crate::ipc::ChatHandle for SessionChat {
    fn id(&self) -> String {
        self.0.chat_id.clone()
    }

    fn project(&self) -> PathBuf {
        self.0.project_dir().to_path_buf()
    }

    fn root(&self) -> PathBuf {
        let root = self.0.root_dir();
        root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
    }

    fn agent_results(&self, home: &std::path::Path) -> Option<PathBuf> {
        self.0.saved_results(home)
    }

    fn temp_root(&self) -> Option<crate::pysandbox::chat_tmp::TempRoot> {
        self.0.temp_root()
    }

    fn approve_run(&self, run: &crate::ipc::RunApproval) -> Result<crate::ipc::Approval, String> {
        self.0.approve_run_as(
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
        self.0.ask_secrets(rows).map(|(_, waiter)| waiter)
    }

    fn wait_card(
        &self,
        card: &str,
        command: &str,
        tool_call: Option<String>,
    ) -> crate::ipc::CardWaiter {
        self.0.wait_card(card, command, tool_call)
    }

    fn note_run_lost(&self) {
        // only a note: it rides with the user's next message or the end of a turn, never starts
        // one (a Stop must stay stopped), and no send runs in a Drop on an async worker
        self.0.note_lost_run();
    }

    fn expire_run_card(&self, request_id: &str) {
        self.0.expire_run_card(request_id);
    }

    fn note_vault_writes(&self, rels: &[String]) -> Vec<String> {
        self.0.note_vault_writes(rels)
    }

    fn note_late(&self, text: String) {
        self.0.note_late(text);
    }

    fn begin_run(&self) -> Result<Option<crate::ipc::RunLease>, String> {
        self.0.begin_run().map(Some)
    }

    fn count_secret_prompt(&self) -> Result<(), String> {
        self.0.take_entry_prompt()
    }

    fn skill_chat_allowance(&self, key: &str) -> Option<crate::plugin_secrets::SkillRun> {
        self.0.skill_chat_allowance(key)
    }

    fn route_of_key(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
        self.0.tool_route(key)
    }

    fn shell_route_open(&self) -> bool {
        self.0.shell_route_open()
    }

    fn backend_pid(&self) -> Option<u32> {
        self.0.backend_pid()
    }

    fn agent_levels(&self) -> usize {
        self.0.agent_levels()
    }

    fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        self.0.serve_plugin_call(session, call, tool, digest)
    }

    fn plugin_call_ready<'a>(
        &'a self,
        session: &'a str,
        call: &'a str,
        presented: Option<(&'a str, &'a str)>,
    ) -> crate::ipc::BoxFuture<'a, ()> {
        self.0.plugin_call_ready(session, call, presented)
    }

    fn tools_starting(&self) -> bool {
        self.0.tools_starting()
    }
}
