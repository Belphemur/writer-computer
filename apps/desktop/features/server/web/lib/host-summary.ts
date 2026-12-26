// Terse one-line host summaries shared by the setup Done step and the Settings > Server row
// (SPECs/server-mode-spec.md §5.2): vault, agents and gateway state.
import type { HostAgent, HostInfo } from "../ipc";

const BACKEND_LABELS: Record<string, string> = {
  claude: "Claude Code",
  opencode: "OpenCode",
};

export const backendLabel = (backend: string) => BACKEND_LABELS[backend] ?? backend;

/** The agents a host can run: Claude, which is the core's own, and every other one whose feature the
 *  host reports as live. Setup offers no install and no login for the rest. */
export function runnableBackends(info: HostInfo | null): string[] {
  return Object.keys(BACKEND_LABELS).filter(
    (id) => id === "claude" || info?.features?.includes(id),
  );
}

/** `Claude Code 2.1.325 · OpenCode not installed` (or `No agents` when none are reported). */
export function agentSummary(agents: readonly HostAgent[] | undefined): string {
  if (!agents || agents.length === 0) return "No agents";
  return agents
    .map((a) => {
      if (!a.installed) return `${backendLabel(a.backend)} not installed`;
      const version = a.version ? ` ${a.version}` : "";
      const issue = a.versionIssue ? ` (${a.versionIssue})` : "";
      return `${backendLabel(a.backend)}${version}${issue}`;
    })
    .join(" · ");
}

/** `Gateway: not configured` for `unconfigured`/absent, else `Gateway: <state>` (spec §6.10). */
export function gatewaySummary(gateway: { state?: string | null } | undefined): string {
  const state = gateway?.state?.trim();
  if (!state || state === "unconfigured") return "Gateway: not configured";
  return `Gateway: ${state}`;
}
