//! Which sub-agents are working in a chat's turn, who made a tool call, and how each run is going.
//! Tauri-free, pure. The one place that decides a sub-agent's life (ADR "Track sub-agent
//! lifecycle from the CLI's completion signal ...").
//!
//! Three jobs for the runner (`SPECs/agent-roles-spec.md` section 2, ADR item 5):
//!
//! - Attribution: a tool call carries `parentToolCallId`, the id of the `Agent`/`Task` call that
//!   launched the sub-agent making it; that call's `subagent_type` gives the role label of the
//!   Changes card ([`SubTracker::author_of`]).
//! - Keeping the turn open: the card of a turn is finished at its `turn-finished`, but a sub-agent
//!   can outlive the first `result` (a background task, woken later by `task_notification`). The
//!   turn counts as busy while any launch call has no result yet or any task is listed
//!   ([`SubTracker::busy`]).
//! - Lifecycle (`subagent-status`): `running` from the launch; a launch result that says the run
//!   went to the background ([`TaskSignal::AsyncLaunched`], `run_in_background`, or the task's
//!   `is_backgrounded`) is "running in background", never the outcome; a background run ends only
//!   with the CLI's `task_notification`, whose own report is its result; a foreground run ends
//!   with its launch result, which is its report. A final state is never overwritten; a
//!   notification can still add the report to a state `task_updated` already settled.
//! - Report (`subagent-status.report`, the one source of a run's report on every backend): the
//!   first that arrives of the hand-back's (the input key the tool table names, `Args::report`;
//!   the hand-back returning `Ok` ends the run with it), the completion signal's
//!   (`TaskSignal::Notified`) and a foreground launch's result. Normally the hand-back's: it
//!   returns before the CLI's signals. It follows a final state at most once, so a later source
//!   adds nothing.

use super::events::{AgentEvent, SubagentRunStatus, TaskSignal, ToolOutcome, TurnFinishReason};
use super::roles::role_label;
use super::subagents::{info_of_type, launch_label, LaunchInfo};
use super::tool_table::ToolTable;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Who made a call: the role label and the launch call of the sub-agent run it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub label: String,
    /// The `Agent`/`Task` call id: what the UI keys the sub-agent card by.
    pub call_id: String,
}

#[derive(Default)]
struct Launch {
    /// The role label, known once the call's input is complete.
    label: Option<String>,
    /// The launch call has its `tool_result`.
    finished: bool,
    /// Runs on after its launch result.
    background: bool,
    /// The state last told to the UI.
    status: Option<SubagentRunStatus>,
    /// The final state carried the report already.
    reported: bool,
    /// The run's own `SubagentHandback` returned: what follows from the CLI for this run (a
    /// closing message) is its tail, not a new run. Cleared when the run resumes.
    handed_back: bool,
    /// Resumed by a message and not ended since: it keeps the turn open only while a task of the
    /// CLI is live (a resumed run the CLI never announced must not hold a turn open for good).
    revived: bool,
    /// A resume call (`Role::Resume`): a run only once the CLI starts a task for it, and its own
    /// result (the CLI says the message went) never says anything of that run's end.
    resume: bool,
    /// Who the run is, as `subagent-started` said (the runner reports it with
    /// [`SubTracker::note_started`]): a resume copies it.
    info: Option<LaunchInfo>,
}

/// What one step of a sub-agent says to the pane, whatever the backend: the message it belongs
/// to under its launch call, then its model when that changed since the last step of the same
/// run (`last_model` is that run's last reported one; the backend skips placeholder models before
/// asking). One place for both mappers.
pub fn subagent_step(
    message_id: &str,
    parent_tool_call_id: &str,
    model: Option<&str>,
    last_model: &mut Option<String>,
) -> Vec<AgentEvent> {
    let mut out = vec![AgentEvent::SubagentMessage {
        message_id: message_id.to_string(),
        parent_tool_call_id: parent_tool_call_id.to_string(),
    }];
    if let Some(model) = model {
        if last_model.as_deref() != Some(model) {
            *last_model = Some(model.to_string());
            out.push(AgentEvent::SubagentModel {
                tool_call_id: parent_tool_call_id.to_string(),
                model: model.to_string(),
            });
        }
    }
    out
}

pub struct SubTracker {
    /// The chat's backend's tools: which call launches a sub-agent or hands a report back.
    tools: &'static ToolTable,
    /// Parent call id by call id, for the calls a sub-agent made.
    parents: HashMap<String, String>,
    launches: HashMap<String, Launch>,
    tasks: HashSet<String>,
    /// The launch call each task id belongs to. A task the CLI starts again (the orchestrator
    /// resumed the run with a message) keeps its id but names the message's call in
    /// `tool_use_id`; this map still finds the run.
    task_launch: HashMap<String, String>,
    /// The hand-back calls (a sub-agent delivering its report), by call id, with the report their
    /// input carries (the key the tool table names, `Args::report`) once it arrived.
    handbacks: HashMap<String, Option<String>>,
    /// Every call id seen, the main agent's too (`must_confine` tells a main call from one never
    /// seen).
    seen: HashSet<String>,
}

/// What the tracker decided about one event, by where it goes: a resume (`running` after an end)
/// is sent before the child event that caused it, so the UI knows where in the run's calls it
/// restarted; everything else follows the event. The runner and the golden harness apply it in
/// that order.
#[derive(Debug, Default, PartialEq)]
pub struct Decided {
    pub before: Vec<AgentEvent>,
    pub after: Vec<AgentEvent>,
}

impl Decided {
    fn after(after: Vec<AgentEvent>) -> Self {
        Self {
            before: Vec::new(),
            after,
        }
    }

    /// Every decision in the order it is applied.
    pub fn into_vec(self) -> Vec<AgentEvent> {
        let mut all = self.before;
        all.extend(self.after);
        all
    }
}

impl SubTracker {
    pub fn new(tools: &'static ToolTable) -> Self {
        Self {
            tools,
            parents: HashMap::new(),
            launches: HashMap::new(),
            tasks: HashSet::new(),
            task_launch: HashMap::new(),
            handbacks: HashMap::new(),
            seen: HashSet::new(),
        }
    }

    /// Feeds one mapped event; returns the `subagent-status` events it decides.
    pub fn observe(&mut self, ev: &AgentEvent) -> Decided {
        match ev {
            AgentEvent::ToolCallStarted {
                tool_call_id,
                tool,
                parent_tool_call_id,
                ..
            } => {
                self.seen.insert(tool_call_id.clone());
                let resume = self.tools.is_resume(tool);
                if self.tools.is_launch(tool) || resume {
                    self.launches
                        .entry(tool_call_id.clone())
                        .or_default()
                        .resume = resume;
                }
                let Some(p) = parent_tool_call_id else {
                    return Decided::default();
                };
                self.parents.insert(tool_call_id.clone(), p.clone());
                // the sub-agent's last tool: it delivers the run's report, so the run is over when
                // it returns
                if self.tools.is_handback(tool) {
                    self.handbacks.insert(tool_call_id.clone(), None);
                    self.resumed(p, Child::Handback)
                } else {
                    self.resumed(p, Child::Work)
                }
            }
            AgentEvent::SubagentMessage {
                parent_tool_call_id,
                ..
            } => self.resumed(parent_tool_call_id, Child::Message),
            AgentEvent::ToolCallInput {
                tool_call_id,
                input,
                ..
            } => {
                if self.handbacks.contains_key(tool_call_id) {
                    let report = self.handback_report(input);
                    self.handbacks.insert(tool_call_id.clone(), report);
                    return Decided::default();
                }
                // a resume call names no type: its run takes its label from the run it continues
                if let Some(launch) = self.launches.get_mut(tool_call_id).filter(|l| !l.resume) {
                    launch.label = launch_label(self.tools, input);
                    launch.background |= self
                        .tools
                        .launch_args()
                        .and_then(|a| a.background.as_deref())
                        .is_some_and(|k| input.get(k) == Some(&Value::Bool(true)));
                }
                Decided::default()
            }
            AgentEvent::ToolCallFinished {
                tool_call_id,
                output,
                outcome,
                ..
            } => {
                // the sub-agent handed its report back: the run is over, whatever else is said, and
                // the report its input carried is the run's unless one arrived first. The call is
                // forgotten at its result, whatever the outcome.
                let handed_back = self
                    .handbacks
                    .remove(tool_call_id)
                    .filter(|_| *outcome == ToolOutcome::Ok)
                    .and_then(|report| Some((self.parents.get(tool_call_id)?.clone(), report)));
                Decided::after(match handed_back {
                    Some((run, report)) => {
                        if let Some(l) = self.launches.get_mut(&run) {
                            l.handed_back = true;
                        }
                        self.settle(&run, SubagentRunStatus::Completed, report)
                    }
                    None => self.on_launch_result(tool_call_id, output, *outcome),
                })
            }
            _ => Decided::default(),
        }
    }

    /// The report a hand-back's input carries, under the key the tool table names; `None` when
    /// it is missing or blank.
    fn handback_report(&self, input: &Value) -> Option<String> {
        let key = self.tools.handback_args()?.report.as_deref()?;
        nonblank(input.get(key)?.as_str()?)
    }

    /// The launch call got its `tool_result`.
    fn on_launch_result(
        &mut self,
        call: &str,
        output: &str,
        outcome: ToolOutcome,
    ) -> Vec<AgentEvent> {
        let Some(launch) = self.launches.get_mut(call) else {
            return Vec::new();
        };
        launch.finished = true;
        if launch.resume {
            return Vec::new();
        }
        match outcome {
            // the run never started
            ToolOutcome::Error => self.settle(call, SubagentRunStatus::Failed, None),
            ToolOutcome::Rejected => self.settle(call, SubagentRunStatus::Stopped, None),
            ToolOutcome::Ok if launch.background => self.running(call),
            ToolOutcome::Ok => {
                let report = nonblank(output);
                self.settle(call, SubagentRunStatus::Completed, report)
            }
        }
    }

    /// Feeds one task line; returns the `subagent-status` events it decides. Ids that are not a
    /// launch call (a sub-agent's own `Bash` task) only keep the turn busy.
    pub fn on_task(&mut self, signal: &TaskSignal) -> Vec<AgentEvent> {
        match signal {
            TaskSignal::Started {
                task,
                call,
                background,
            } => {
                self.tasks.insert(task.clone());
                let Some(call) = self.launch_of(task, call.as_deref()) else {
                    return Vec::new();
                };
                self.task_launch.insert(task.clone(), call.clone());
                if let Some(l) = self.launches.get_mut(&call) {
                    l.background |= *background;
                    // the CLI starts the same task again when the orchestrator resumes the run
                    // with a message: it is working again, before any call of it shows
                    if l.status.is_some_and(SubagentRunStatus::is_final) {
                        return self.revive(&call);
                    }
                }
                self.running(&call)
            }
            TaskSignal::Resumed {
                task,
                call,
                agent_type,
            } => self.on_resumed(task, call, agent_type.as_deref()),
            TaskSignal::Updated { task, call, status } => {
                self.tasks.remove(task);
                let call = self.launch_of(task, call.as_deref());
                self.settle_task(call.as_deref(), *status, None)
            }
            TaskSignal::Notified {
                task,
                call,
                status,
                report,
            } => {
                self.tasks.remove(task);
                let call = self.launch_of(task, call.as_deref());
                self.settle_task(call.as_deref(), *status, report.clone())
            }
            TaskSignal::AsyncLaunched { call } => {
                let Some(l) = self.launches.get_mut(call) else {
                    return Vec::new();
                };
                l.background = true;
                self.running(call)
            }
        }
    }

    /// The CLI started a task for a resume call: the call's own run starts, of the kind of the run
    /// it continues (that run's label and `subagent-started`, or, when this process never saw it,
    /// the type the task line names). A call that is not a resume call of this tracker is nothing.
    fn on_resumed(&mut self, task: &str, call: &str, agent_type: Option<&str>) -> Vec<AgentEvent> {
        self.tasks.insert(task.to_string());
        if !self.launches.get(call).is_some_and(|l| l.resume) {
            return Vec::new();
        }
        let before_call = self
            .task_launch
            .insert(task.to_string(), call.to_string())
            .filter(|b| b != call);
        let before = before_call.as_ref().and_then(|b| self.launches.get(b));
        let label = before
            .and_then(|l| l.label.clone())
            .or_else(|| agent_type.map(role_label));
        let info = before
            .and_then(|l| l.info.clone())
            .or_else(|| agent_type.map(info_of_type))
            .unwrap_or(LaunchInfo {
                role: None,
                name: String::new(),
                model: None,
            });
        // the run it continues cannot still be working: the CLI has restarted its task, so what
        // that card showed was cut off (it never stays `running`)
        let mut out = match before_call {
            Some(b)
                if self.launches.get(&b).and_then(|l| l.status)
                    == Some(SubagentRunStatus::Running) =>
            {
                self.settle(&b, SubagentRunStatus::Interrupted, None)
            }
            _ => Vec::new(),
        };
        let Some(l) = self.launches.get_mut(call) else {
            return out;
        };
        l.label = label;
        l.background = true;
        l.info = Some(info.clone());
        out.push(AgentEvent::SubagentStarted {
            tool_call_id: call.to_string(),
            role: info.role,
            name: info.name,
            model: info.model,
        });
        out.extend(self.running(call));
        out
    }

    /// The runner told the pane who a launch call's run is: kept for the resumes of that run.
    pub fn note_started(&mut self, call: &str, info: LaunchInfo) {
        if let Some(l) = self.launches.get_mut(call) {
            l.info = Some(info);
        }
    }

    /// The launch call a task line is about: the call it names when that is a launch call, else the
    /// launch its task id was started for (a resumed run's task names the message's call).
    fn launch_of(&self, task: &str, call: Option<&str>) -> Option<String> {
        call.filter(|c| self.launches.contains_key(*c))
            .or_else(|| self.task_launch.get(task).map(String::as_str))
            .filter(|c| self.launches.contains_key(*c))
            .map(String::from)
    }

    fn settle_task(
        &mut self,
        call: Option<&str>,
        status: SubagentRunStatus,
        report: Option<String>,
    ) -> Vec<AgentEvent> {
        match call.filter(|c| self.launches.contains_key(*c)) {
            Some(call) => self.settle(call, status, report),
            None => Vec::new(),
        }
    }

    /// `running`, once, unless the run already has a state.
    fn running(&mut self, call: &str) -> Vec<AgentEvent> {
        match self.launches.get_mut(call) {
            Some(l) if l.status.is_none() => {
                l.status = Some(SubagentRunStatus::Running);
                vec![status_event(call, SubagentRunStatus::Running, None)]
            }
            _ => Vec::new(),
        }
    }

    /// A final state; never overwritten, but the report may follow it once.
    fn settle(
        &mut self,
        call: &str,
        status: SubagentRunStatus,
        report: Option<String>,
    ) -> Vec<AgentEvent> {
        let Some(l) = self.launches.get_mut(call) else {
            return Vec::new();
        };
        match l.status {
            Some(s) if s.is_final() => {
                if report.is_none() || l.reported {
                    return Vec::new();
                }
                l.reported = true;
                vec![status_event(call, s, report)]
            }
            _ => {
                l.status = Some(status);
                l.revived = false;
                l.reported = report.is_some();
                vec![status_event(call, status, report)]
            }
        }
    }

    /// An ended run works again: the orchestrator resumed it. The CLI says so first, with a new
    /// `task_started` for the same task (see [`SubTracker::on_task`]); this is the fallback for a
    /// resume that was not announced, read from a child event after the end (the CLI keeps the
    /// run's launch call as the parent of everything it does). Only a real event, never a guess,
    /// and not every child event counts:
    ///
    /// - the run's own handback is its end, not new work (it counts only when an earlier handback
    ///   already returned);
    /// - a message right after a handback is the run's tail, so it does not count either;
    /// - a message never revives a `failed` or `stopped` run (only a tool call does): a wrong
    ///   revival of a run that is not working could never end.
    fn resumed(&mut self, run: &str, child: Child) -> Decided {
        let Some(l) = self.launches.get(run) else {
            return Decided::default();
        };
        let Some(status) = l.status.filter(|s| s.is_final()) else {
            return Decided::default();
        };
        let leaves_any_end = matches!(
            status,
            SubagentRunStatus::Completed | SubagentRunStatus::Interrupted
        );
        let counts = match child {
            Child::Work => true,
            Child::Message => leaves_any_end && !l.handed_back,
            Child::Handback => leaves_any_end && l.handed_back,
        };
        if !counts {
            return Decided::default();
        }
        Decided {
            before: self.revive(run),
            after: Vec::new(),
        }
    }

    /// The run works again: running, its report not yet given, its handback not yet returned.
    fn revive(&mut self, run: &str) -> Vec<AgentEvent> {
        let Some(l) = self.launches.get_mut(run) else {
            return Vec::new();
        };
        l.status = Some(SubagentRunStatus::Running);
        l.reported = false;
        l.handed_back = false;
        l.revived = true;
        vec![status_event(run, SubagentRunStatus::Running, None)]
    }

    /// Every run still `running` ends as `status`: its process is gone, or the last turn ended
    /// and nothing can say more. The one place a card without an end signal gets its end.
    pub fn end_running(&mut self, status: SubagentRunStatus) -> Vec<AgentEvent> {
        let mut calls: Vec<String> = self
            .launches
            .iter()
            .filter(|(_, l)| l.status == Some(SubagentRunStatus::Running))
            .map(|(c, _)| c.clone())
            .collect();
        calls.sort();
        calls
            .iter()
            .flat_map(|c| self.settle(c, status, None))
            .collect()
    }

    /// Must a call be confined to reading (`read_only_role`)? Fails closed: when the call may be a
    /// sub-agent's of a role `read_only` names, or its author cannot be told.
    /// - made by a sub-agent (it has a parent): by that run's role, and a run whose role is not
    ///   known (its launch input is not complete) is confined;
    /// - seen, with no parent: the main agent's own, never confined;
    /// - never seen, or no call id at all (the hook came before the call's line, or without its id):
    ///   confined while any run that is a read-only role's, or of a role not known yet, is running.
    pub fn must_confine(&self, call_id: Option<&str>, read_only: &dyn Fn(&str) -> bool) -> bool {
        if let Some(id) = call_id {
            if let Some(parent) = self.parents.get(id) {
                return self
                    .launches
                    .get(parent)
                    .and_then(|l| l.label.as_deref())
                    .is_none_or(read_only);
            }
            if self.seen.contains(id) {
                return false;
            }
        }
        self.launches.values().any(|l| {
            (!l.finished || l.status == Some(SubagentRunStatus::Running))
                && l.label.as_deref().is_none_or(read_only)
        })
    }

    /// The sub-agent that made `call_id`; `None` for the main agent's own calls.
    pub fn author_of(&self, call_id: Option<&str>) -> Option<Author> {
        let parent = self.parents.get(call_id?)?;
        Some(Author {
            label: self.launches.get(parent)?.label.clone()?,
            call_id: parent.clone(),
        })
    }

    /// How many hand-back calls wait for their result (tests).
    #[cfg(test)]
    fn handbacks_held(&self) -> usize {
        self.handbacks.len()
    }

    #[cfg(test)]
    fn status_of(&self, call: &str) -> Option<SubagentRunStatus> {
        self.launches.get(call)?.status
    }

    /// A launch call has no result yet, a run is working (a background run has no end before its
    /// notification or handback), or a task is running.
    pub fn busy(&self) -> bool {
        !self.tasks.is_empty()
            || self.launches.values().any(|l| {
                !l.finished || (l.status == Some(SubagentRunStatus::Running) && !l.revived)
            })
    }

    /// The main turn ended. Returns whether it stays open (the turn completed and a sub-agent is
    /// still working) and the events of the runs it ended. When it closes, every run that never
    /// got its end signal ends as interrupted (the one place a card without an end gets its end),
    /// and what only held that turn open (launches without a result, tasks) is forgotten. Settled
    /// runs, their roles and their calls are kept: a later turn can resume them.
    pub fn on_turn_finished(&mut self, reason: TurnFinishReason) -> (bool, Vec<AgentEvent>) {
        if reason == TurnFinishReason::Completed && self.busy() {
            return (true, Vec::new());
        }
        let ended = self.end_running(SubagentRunStatus::Interrupted);
        self.tasks.clear();
        for l in self.launches.values_mut() {
            l.finished = true;
            l.revived = false;
        }
        (false, ended)
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.tools);
    }
}

/// What a child event of a run is, for [`SubTracker::resumed`].
#[derive(Clone, Copy)]
enum Child {
    /// A tool call other than the handback.
    Work,
    /// A message the sub-agent wrote.
    Message,
    /// The run's own `SubagentHandback` call.
    Handback,
}

/// A report as the tracker keeps it: `None` when blank.
fn nonblank(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_string())
}

fn status_event(call: &str, status: SubagentRunStatus, report: Option<String>) -> AgentEvent {
    AgentEvent::SubagentStatus {
        tool_call_id: call.to_string(),
        status,
        report,
    }
}

/// A tracker on Claude's table (tests).
#[cfg(test)]
impl Default for SubTracker {
    fn default() -> Self {
        Self::new(crate::agent::backend::claude().tools())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tool_table::Role;
    use serde_json::json;
    use SubagentRunStatus::{Completed, Failed, Interrupted, Running, Stopped};

    fn started(t: &mut SubTracker, call: &str, tool: &str, parent: Option<&str>) {
        t.observe(&AgentEvent::ToolCallStarted {
            tool_call_id: call.into(),
            tool: tool.into(),
            parent_tool_call_id: parent.map(String::from),
            message_id: "m".into(),
            foreign: false,
        });
    }

    fn input(t: &mut SubTracker, call: &str, input: Value) {
        t.observe(&AgentEvent::ToolCallInput {
            tool_call_id: call.into(),
            input,
            writer_command: None,
        });
    }

    fn result(
        t: &mut SubTracker,
        call: &str,
        output: &str,
        outcome: ToolOutcome,
    ) -> Vec<AgentEvent> {
        t.observe(&AgentEvent::ToolCallFinished {
            tool_call_id: call.into(),
            output: output.into(),
            is_error: outcome == ToolOutcome::Error,
            outcome,
            truncated: false,
        })
        .into_vec()
    }

    fn st(call: &str, status: SubagentRunStatus, report: Option<&str>) -> AgentEvent {
        status_event(call, status, report.map(String::from))
    }

    fn started_task(call: &str, background: bool) -> TaskSignal {
        TaskSignal::Started {
            task: "t1".into(),
            call: Some(call.into()),
            background,
        }
    }

    fn notified(call: &str, status: SubagentRunStatus, report: Option<&str>) -> TaskSignal {
        TaskSignal::Notified {
            task: "t1".into(),
            call: Some(call.into()),
            status,
            report: report.map(String::from),
        }
    }

    #[test]
    fn a_sub_agent_call_is_attributed_to_its_launch_calls_role() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        input(&mut t, "a1", json!({"subagent_type": "writer-worker"}));
        started(&mut t, "w1", "Write", Some("a1"));
        started(&mut t, "m1", "Write", None);
        assert_eq!(
            t.author_of(Some("w1")),
            Some(Author {
                label: "worker".into(),
                call_id: "a1".into()
            })
        );
        assert_eq!(t.author_of(Some("m1")), None, "the main agent's own call");
        assert_eq!(t.author_of(None), None);
        assert_eq!(t.author_of(Some("unknown")), None);
    }

    #[test]
    fn busy_while_a_launch_has_no_result_or_a_task_runs() {
        let mut t = SubTracker::default();
        assert!(!t.busy());
        started(&mut t, "a1", "Task", None);
        assert!(t.busy());
        result(&mut t, "a1", "", ToolOutcome::Ok);
        assert!(!t.busy());
        t.on_task(&started_task("zz", false));
        assert!(t.busy());
        t.on_task(&notified("zz", Completed, None));
        assert!(!t.busy());
        started(&mut t, "r1", "Read", None);
        assert!(!t.busy(), "only launch calls count");
        started(&mut t, "a2", "Agent", None);
        t.clear();
        assert!(!t.busy());
    }

    #[test]
    fn a_foreground_run_is_done_with_its_result_as_the_report() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        assert_eq!(
            t.on_task(&started_task("a1", false)),
            [st("a1", Running, None)]
        );
        assert_eq!(
            result(&mut t, "a1", "the answer", ToolOutcome::Ok),
            [st("a1", Completed, Some("the answer"))]
        );
        assert!(
            t.on_task(&notified("a1", Completed, None)).is_empty(),
            "an end is final"
        );
    }

    #[test]
    fn a_failed_or_rejected_launch_result_ends_the_run() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        input(&mut t, "a1", json!({"run_in_background": true}));
        assert_eq!(
            result(&mut t, "a1", "boom", ToolOutcome::Error),
            [st("a1", Failed, None)]
        );
        started(&mut t, "a2", "Agent", None);
        assert_eq!(
            result(&mut t, "a2", "", ToolOutcome::Rejected),
            [st("a2", Stopped, None)]
        );
    }

    /// Every way a run is known to be in the background keeps its launch result from ending it.
    #[test]
    fn a_background_launch_result_is_running_never_done() {
        for how in ["input flag", "task is_backgrounded", "async launch result"] {
            let mut t = SubTracker::default();
            started(&mut t, "a1", "Agent", None);
            match how {
                "input flag" => input(&mut t, "a1", json!({"run_in_background": true})),
                "task is_backgrounded" => {
                    t.on_task(&started_task("a1", true));
                }
                _ => {
                    t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
                }
            }
            let after = result(&mut t, "a1", "", ToolOutcome::Ok);
            assert!(
                after.iter().all(
                    |e| !matches!(e, AgentEvent::SubagentStatus { status, .. } if status.is_final())
                ),
                "{how}: the launch result is not the end"
            );
            // the CLI's notification is the end, and carries the report
            assert_eq!(
                t.on_task(&notified("a1", Completed, Some("real report"))),
                [st("a1", Completed, Some("real report"))],
                "{how}"
            );
        }
    }

    #[test]
    fn a_notification_maps_failed_and_killed_and_never_overwrites_an_end() {
        for (status, want) in [(Failed, Failed), (Stopped, Stopped)] {
            let mut t = SubTracker::default();
            started(&mut t, "a1", "Agent", None);
            t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
            result(&mut t, "a1", "", ToolOutcome::Ok);
            assert_eq!(
                t.on_task(&notified("a1", status, None)),
                [st("a1", want, None)]
            );
            assert!(t.on_task(&notified("a1", Completed, None)).is_empty());
        }
    }

    #[test]
    fn the_report_may_follow_a_final_task_update_once() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&started_task("a1", true));
        let updated = TaskSignal::Updated {
            task: "t1".into(),
            call: Some("a1".into()),
            status: Completed,
        };
        assert_eq!(t.on_task(&updated), [st("a1", Completed, None)]);
        assert_eq!(
            t.on_task(&notified("a1", Completed, Some("r"))),
            [st("a1", Completed, Some("r"))]
        );
        assert!(t
            .on_task(&notified("a1", Completed, Some("again")))
            .is_empty());
    }

    #[test]
    fn a_task_that_is_not_a_launch_call_decides_nothing() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        started(&mut t, "b1", "Bash", Some("a1"));
        assert!(t.on_task(&started_task("b1", false)).is_empty());
        assert!(t.busy());
        assert!(t.on_task(&notified("b1", Completed, None)).is_empty());
    }

    #[test]
    fn a_turn_end_with_a_background_run_going_stays_busy_until_its_notification() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&started_task("a1", true));
        t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
        result(&mut t, "a1", "", ToolOutcome::Ok);
        assert!(t.busy(), "the main turn may end; the run has not");
        t.on_task(&notified("a1", Completed, None));
        assert!(!t.busy());
    }

    #[test]
    fn a_sub_agents_handback_ends_its_run_even_without_a_notification() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
        result(&mut t, "a1", "", ToolOutcome::Ok);
        started(&mut t, "h1", "SubagentHandback", Some("a1"));
        assert_eq!(
            result(&mut t, "h1", "ok", ToolOutcome::Ok),
            vec![st("a1", Completed, None)]
        );
        // a notification that does come later still adds the report once
        assert_eq!(
            t.on_task(&notified("a1", Completed, Some("done"))),
            vec![st("a1", Completed, Some("done"))]
        );
    }

    /// The table's hand-back call of run `run`, with `report` in the input key the table names
    /// for it (`None`: no such key in the input).
    fn handback(t: &mut SubTracker, call: &str, run: &str, report: Option<&str>) {
        let tools = t.tools;
        started(t, call, tools.name_of(Role::Handback).unwrap(), Some(run));
        let key = tools
            .handback_args()
            .and_then(|a| a.report.clone())
            .unwrap();
        let mut body = serde_json::Map::new();
        if let Some(r) = report {
            body.insert(key, Value::String(r.into()));
        }
        input(t, call, Value::Object(body));
    }

    /// A background run that has gone to the background (its launch result came).
    fn background_run(t: &mut SubTracker, call: &str) {
        let tools = t.tools;
        started(t, call, tools.name_of(Role::Launch).unwrap(), None);
        t.on_task(&TaskSignal::AsyncLaunched { call: call.into() });
        result(t, call, "", ToolOutcome::Ok);
    }

    #[test]
    fn a_handback_settles_the_run_with_the_report_its_input_carries() {
        let mut t = SubTracker::default();
        background_run(&mut t, "a1");
        handback(&mut t, "h1", "a1", Some("## Found\n- one"));
        assert_eq!(
            result(&mut t, "h1", "ok", ToolOutcome::Ok),
            [st("a1", Completed, Some("## Found\n- one"))]
        );
        // the run has its report: the CLI's completion signal adds nothing
        assert!(t
            .on_task(&notified("a1", Completed, Some("## Found\n- one")))
            .is_empty());
    }

    /// A foreground run: the hand-back's report comes first, the launch result adds nothing.
    #[test]
    fn a_foreground_runs_handback_report_wins_over_its_launch_result() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        handback(&mut t, "h1", "a1", Some("handed back"));
        assert_eq!(
            result(&mut t, "h1", "ok", ToolOutcome::Ok),
            [st("a1", Completed, Some("handed back"))]
        );
        assert!(result(&mut t, "a1", "the launch result", ToolOutcome::Ok).is_empty());
    }

    #[test]
    fn a_handback_with_an_empty_or_no_report_settles_without_one() {
        for report in [None, Some(""), Some("  \n ")] {
            let mut t = SubTracker::default();
            background_run(&mut t, "a1");
            handback(&mut t, "h1", "a1", report);
            assert_eq!(
                result(&mut t, "h1", "ok", ToolOutcome::Ok),
                [st("a1", Completed, None)],
                "{report:?}"
            );
            // the completion signal's report still follows, once
            assert_eq!(
                t.on_task(&notified("a1", Completed, Some("late"))),
                [st("a1", Completed, Some("late"))]
            );
        }
    }

    #[test]
    fn a_failed_or_rejected_handback_does_not_settle_the_run() {
        for outcome in [ToolOutcome::Error, ToolOutcome::Rejected] {
            let mut t = SubTracker::default();
            background_run(&mut t, "a1");
            handback(&mut t, "h1", "a1", Some("never delivered"));
            assert!(
                result(&mut t, "h1", "boom", outcome).is_empty(),
                "{outcome:?}"
            );
            assert_eq!(t.status_of("a1"), Some(Running));
            // the completion signal is then the end, with its own report
            assert_eq!(
                t.on_task(&notified("a1", Completed, Some("from the CLI"))),
                [st("a1", Completed, Some("from the CLI"))]
            );
        }
    }

    /// The first report that arrives is the run's: a completion signal before the hand-back's
    /// result ends the run with its own, and the hand-back then adds nothing.
    #[test]
    fn a_notification_before_the_handbacks_result_is_the_one_end() {
        let mut t = SubTracker::default();
        background_run(&mut t, "a1");
        handback(&mut t, "h1", "a1", Some("from the hand-back"));
        assert_eq!(
            t.on_task(&notified("a1", Completed, Some("from the CLI"))),
            [st("a1", Completed, Some("from the CLI"))]
        );
        assert!(result(&mut t, "h1", "ok", ToolOutcome::Ok).is_empty());
    }

    #[test]
    fn a_handback_retried_after_a_failed_one_settles_with_its_report() {
        let mut t = SubTracker::default();
        background_run(&mut t, "a1");
        handback(&mut t, "h1", "a1", Some("lost"));
        assert!(result(&mut t, "h1", "boom", ToolOutcome::Error).is_empty());
        handback(&mut t, "h2", "a1", Some("delivered"));
        assert_eq!(
            result(&mut t, "h2", "ok", ToolOutcome::Ok),
            [st("a1", Completed, Some("delivered"))]
        );
    }

    /// A run already ended by another signal keeps its state; the hand-back's report follows once.
    #[test]
    fn a_handback_on_a_run_already_ended_adds_only_its_report() {
        for end in [Interrupted, Stopped] {
            let mut t = SubTracker::default();
            background_run(&mut t, "a1");
            t.on_task(&notified("a1", end, None));
            handback(&mut t, "h1", "a1", Some("late"));
            assert_eq!(
                t.status_of("a1"),
                Some(end),
                "{end:?}: the call revives nothing"
            );
            assert_eq!(
                result(&mut t, "h1", "ok", ToolOutcome::Ok),
                [st("a1", end, Some("late"))],
                "{end:?}"
            );
        }
    }

    /// A hand-back is forgotten once its result came, whatever the outcome.
    #[test]
    fn a_handback_is_forgotten_when_its_result_arrives() {
        let mut t = SubTracker::default();
        background_run(&mut t, "a1");
        handback(&mut t, "h1", "a1", Some("one"));
        handback(&mut t, "h2", "a1", Some("two"));
        assert_eq!(t.handbacks_held(), 2);
        result(&mut t, "h1", "boom", ToolOutcome::Error);
        result(&mut t, "h2", "ok", ToolOutcome::Ok);
        assert_eq!(t.handbacks_held(), 0);
    }

    /// Each run of a resumed sub-agent hands back its own report.
    #[test]
    fn a_resumed_runs_handback_carries_its_own_report() {
        let mut t = SubTracker::default();
        background_run(&mut t, "a1");
        handback(&mut t, "h1", "a1", Some("first"));
        result(&mut t, "h1", "ok", ToolOutcome::Ok);
        assert_eq!(
            t.on_task(&started_task("a1", true)),
            [st("a1", Running, None)]
        );
        handback(&mut t, "h2", "a1", Some("second"));
        assert_eq!(
            result(&mut t, "h2", "ok", ToolOutcome::Ok),
            [st("a1", Completed, Some("second"))]
        );
    }

    #[test]
    fn a_process_exit_ends_every_running_run_as_interrupted_and_a_resume_revives_it() {
        let mut t = SubTracker::default();
        for c in ["a1", "a2"] {
            started(&mut t, c, "Agent", None);
            t.on_task(&TaskSignal::AsyncLaunched { call: c.into() });
            result(&mut t, c, "", ToolOutcome::Ok);
        }
        // a2 had ended already
        t.on_task(&TaskSignal::Notified {
            task: "t2".into(),
            call: Some("a2".into()),
            status: Completed,
            report: None,
        });
        assert_eq!(
            t.end_running(Interrupted),
            vec![st("a1", Interrupted, None)]
        );
        assert!(t.end_running(Interrupted).is_empty());
        // the orchestrator resumes a1: its next call has the launch call as parent
        started(&mut t, "w1", "Write", Some("a1"));
        assert_eq!(t.status_of("a1"), Some(Running));
        started(&mut t, "h1", "SubagentHandback", Some("a1"));
        result(&mut t, "h1", "ok", ToolOutcome::Ok);
        assert_eq!(t.status_of("a1"), Some(Completed));
    }

    /// A foreground run: the handback precedes the launch result, which ends it.
    #[test]
    fn a_completed_foreground_run_a_child_call_resumes_and_it_completes_again() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        started(&mut t, "r1", "Read", Some("a1"));
        started(&mut t, "h1", "SubagentHandback", Some("a1"));
        assert!(result(&mut t, "h1", "ok", ToolOutcome::Ok).contains(&st("a1", Completed, None)));
        assert_eq!(
            result(&mut t, "a1", "report one", ToolOutcome::Ok),
            [st("a1", Completed, Some("report one"))]
        );
        assert!(!t.busy());
        // SendMessage from the orchestrator: the run works again
        let resumed = {
            let mut out = Vec::new();
            out.extend(
                t.observe(&AgentEvent::ToolCallStarted {
                    tool_call_id: "r2".into(),
                    tool: "Read".into(),
                    parent_tool_call_id: Some("a1".into()),
                    message_id: "m".into(),
                    foreign: false,
                })
                .before,
            );
            out
        };
        assert_eq!(resumed, [st("a1", Running, None)]);
        // the CLI announces a resumed run with a task; it keeps the turn open like any run
        t.on_task(&started_task("a1", true));
        assert!(t.busy(), "a resumed run keeps the turn open");
        started(&mut t, "h2", "SubagentHandback", Some("a1"));
        assert_eq!(
            t.status_of("a1"),
            Some(Running),
            "its own handback starts nothing"
        );
        assert_eq!(
            result(&mut t, "h2", "ok", ToolOutcome::Ok),
            [st("a1", Completed, None)]
        );
        t.on_task(&notified("a1", Completed, None));
        assert!(!t.busy());
    }

    #[test]
    fn a_completed_background_run_a_child_call_resumes_and_a_notification_ends_it_again() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
        result(&mut t, "a1", "", ToolOutcome::Ok);
        t.on_task(&notified("a1", Completed, Some("first")));
        assert_eq!(t.status_of("a1"), Some(Completed));
        let out = t
            .observe(&AgentEvent::SubagentMessage {
                message_id: "m2".into(),
                parent_tool_call_id: "a1".into(),
            })
            .before;
        assert_eq!(
            out,
            [st("a1", Running, None)],
            "a message of a run that did not hand back"
        );
        t.on_task(&started_task("a1", true));
        assert!(t.busy());
        assert_eq!(
            t.on_task(&notified("a1", Completed, Some("second"))),
            [st("a1", Completed, Some("second"))],
            "the new report is sent again"
        );
        assert!(!t.busy());
    }

    #[test]
    fn a_failed_or_stopped_run_resumes_too() {
        for end in [Failed, Stopped] {
            let mut t = SubTracker::default();
            started(&mut t, "a1", "Agent", None);
            t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
            result(&mut t, "a1", "", ToolOutcome::Ok);
            t.on_task(&notified("a1", end, None));
            started(&mut t, "w1", "Write", Some("a1"));
            assert_eq!(t.status_of("a1"), Some(Running), "{end:?}");
        }
    }

    #[test]
    fn what_the_cli_sends_for_the_runs_own_end_never_resumes_it() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
        result(&mut t, "a1", "", ToolOutcome::Ok);
        started(&mut t, "w1", "Write", Some("a1"));
        // the end signal came before the handback call (task_updated first)
        t.on_task(&TaskSignal::Updated {
            task: "t1".into(),
            call: Some("a1".into()),
            status: Completed,
        });
        started(&mut t, "h1", "SubagentHandback", Some("a1"));
        assert_eq!(
            t.status_of("a1"),
            Some(Completed),
            "the run's own handback call"
        );
        assert!(result(&mut t, "h1", "ok", ToolOutcome::Ok).is_empty());
        // the sub-agent's closing message after its handback is its tail
        let tail = t.observe(&AgentEvent::SubagentMessage {
            message_id: "m9".into(),
            parent_tool_call_id: "a1".into(),
        });
        assert_eq!(tail, Decided::default());
        assert_eq!(t.status_of("a1"), Some(Completed));
        // a call after it is work: the run resumed
        started(&mut t, "w2", "Write", Some("a1"));
        assert_eq!(t.status_of("a1"), Some(Running));
        // a resumed run that only hands back is a run too
        t.observe(&AgentEvent::ToolCallFinished {
            tool_call_id: "w2".into(),
            output: String::new(),
            is_error: false,
            outcome: ToolOutcome::Ok,
            truncated: false,
        });
        started(&mut t, "h2", "SubagentHandback", Some("a1"));
        result(&mut t, "h2", "ok", ToolOutcome::Ok);
        assert_eq!(t.status_of("a1"), Some(Completed));
        started(&mut t, "h3", "SubagentHandback", Some("a1"));
        assert_eq!(
            t.status_of("a1"),
            Some(Running),
            "a second handback is a second run"
        );
    }

    /// The only first `running` that comes from an event (a background launch's result) is not a
    /// resume: it follows its event, never moves before it.
    #[test]
    fn only_a_resume_goes_before_its_event_a_background_launch_running_follows_it() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        input(&mut t, "a1", json!({"run_in_background": true}));
        let d = t.observe(&AgentEvent::ToolCallFinished {
            tool_call_id: "a1".into(),
            output: String::new(),
            is_error: false,
            outcome: ToolOutcome::Ok,
            truncated: false,
        });
        assert!(d.before.is_empty());
        assert_eq!(d.after, [st("a1", Running, None)]);
        // a resume does
        t.on_task(&notified("a1", Completed, None));
        let d = t.observe(&AgentEvent::ToolCallStarted {
            tool_call_id: "w1".into(),
            tool: "Write".into(),
            parent_tool_call_id: Some("a1".into()),
            message_id: "m".into(),
            foreign: false,
        });
        assert_eq!(d.before, [st("a1", Running, None)]);
        assert!(d.after.is_empty());
    }

    /// The real CLI (2.1.326, a run resumed with `SendMessage`) starts the same task again before
    /// any child event: that is the resume, text-only answers included.
    #[test]
    fn a_task_started_again_for_an_ended_run_resumes_it_and_its_second_report_is_given() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&started_task("a1", true));
        result(&mut t, "a1", "", ToolOutcome::Ok);
        started(&mut t, "h1", "SubagentHandback", Some("a1"));
        result(&mut t, "h1", "ok", ToolOutcome::Ok);
        assert_eq!(
            t.on_task(&notified("a1", Completed, Some("first"))),
            [st("a1", Completed, Some("first"))]
        );
        // a closing message after the handback is the tail: it revives nothing
        assert_eq!(
            t.observe(&AgentEvent::SubagentMessage {
                message_id: "m".into(),
                parent_tool_call_id: "a1".into(),
            }),
            Decided::default()
        );
        assert_eq!(
            t.on_task(&started_task("a1", true)),
            [st("a1", Running, None)]
        );
        assert!(t.busy(), "its task is live");
        assert_eq!(
            t.on_task(&notified("a1", Completed, Some("second"))),
            [st("a1", Completed, Some("second"))]
        );
        assert!(!t.busy());
    }

    /// A resume of a run that still shows `running` cannot leave it so: its task was restarted.
    #[test]
    fn a_resume_settles_the_run_it_continues_when_that_still_runs() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&TaskSignal::Started {
            task: "t".into(),
            call: Some("a1".into()),
            background: true,
        });
        started(&mut t, "r1", "SendMessage", None);
        let out = t.on_task(&TaskSignal::Resumed {
            task: "t".into(),
            call: "r1".into(),
            agent_type: Some("writer-worker".into()),
        });
        assert_eq!(out[0], st("a1", Interrupted, None));
        assert!(
            matches!(&out[1], AgentEvent::SubagentStarted { role: Some(r), .. } if r == "worker")
        );
        assert_eq!(out[2], st("r1", Running, None));
        assert_eq!(t.status_of("a1"), Some(Interrupted));
    }

    #[test]
    fn a_bare_message_never_revives_a_stopped_or_failed_run() {
        for end in [Stopped, Failed] {
            let mut t = SubTracker::default();
            started(&mut t, "a1", "Agent", None);
            t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
            result(&mut t, "a1", "", ToolOutcome::Ok);
            t.on_task(&notified("a1", end, None));
            let d = t.observe(&AgentEvent::SubagentMessage {
                message_id: "m".into(),
                parent_tool_call_id: "a1".into(),
            });
            assert_eq!(d, Decided::default());
            assert_eq!(t.status_of("a1"), Some(end));
        }
    }

    /// A revival without a live task (a child call the CLI never announced) does not hold a turn
    /// open for good: the turn's close ends it, and settled runs stay known for a later resume.
    #[test]
    fn a_revived_run_with_no_end_signal_ends_at_the_next_turn_close() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        t.on_task(&TaskSignal::AsyncLaunched { call: "a1".into() });
        result(&mut t, "a1", "", ToolOutcome::Ok);
        t.on_task(&notified("a1", Completed, None));
        started(&mut t, "w1", "Write", Some("a1"));
        assert_eq!(t.status_of("a1"), Some(Running));
        assert!(!t.busy(), "no task is live for it");
        let (keep, ended) = t.on_turn_finished(TurnFinishReason::Completed);
        assert!(!keep);
        assert_eq!(ended, [st("a1", Interrupted, None)]);
        // still known: attribution and a later resume work in the next turn
        started(&mut t, "w2", "Write", Some("a1"));
        assert_eq!(t.status_of("a1"), Some(Running));
        // a run working with a live task keeps the turn open
        t.on_task(&started_task("a1", true));
        assert_eq!(
            t.on_turn_finished(TurnFinishReason::Completed),
            (true, vec![])
        );
        t.on_task(&notified("a1", Completed, None));
        assert!(!t.on_turn_finished(TurnFinishReason::Completed).0);
    }

    #[test]
    fn closing_a_turn_keeps_the_roles_of_settled_runs() {
        let mut t = SubTracker::default();
        started(&mut t, "a1", "Agent", None);
        input(&mut t, "a1", json!({"subagent_type": "writer-worker"}));
        started(&mut t, "w1", "Write", Some("a1"));
        result(&mut t, "a1", "done", ToolOutcome::Ok);
        t.on_turn_finished(TurnFinishReason::Completed);
        assert_eq!(
            t.author_of(Some("w1")).map(|a| a.label),
            Some("worker".into())
        );
    }

    #[test]
    fn interrupted_is_final_and_never_a_cli_word() {
        assert!(Interrupted.is_final());
        assert_eq!(SubagentRunStatus::from_cli("interrupted"), Running);
    }
}
