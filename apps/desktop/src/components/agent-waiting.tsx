/** The one line on a card while a tool call of the agent is blocked on its answer (every route:
 *  the call returns the answer itself, no message to send). Shared by the agent pane's cards and
 *  the skills feature's review. */
export function AgentWaiting() {
  return (
    <p data-agent-waiting className="text-[12px] text-[var(--text-muted)]">
      The agent is waiting for your answer.
    </p>
  );
}
