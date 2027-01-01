// Terse one-line host summaries shared by the setup Done step and the Settings > Server row
// (SPECs/server-mode-spec.md §5.2): vault, agents and gateway state.
import { FEATURE_MANIFESTS } from "@/lib/features/manifests";
import type { HostAgent, HostCheck, HostInfo, HostSummary } from "../ipc";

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

/** The address is not the one the server was paired at: what it was and what it is, or null. */
export const changedAddressText = ({
  address,
  addressWas,
}: Pick<HostSummary, "address" | "addressWas">): string | null =>
  addressWas ? `Address changed: ${addressWas} → ${address}` : null;

const featureName = (id: string) => FEATURE_MANIFESTS.find((m) => m.id === id)?.name ?? id;

export type HostTrouble = { tone: "warning" | "danger"; text: string };

/** What keeps a connected host from working as its settings say, the gravest first: one line, or null
 *  when nothing does. */
export function hostTrouble(
  host: Partial<Pick<HostCheck, "safeMode" | "crashDisabled" | "gateway">>,
): HostTrouble | null {
  if (host.safeMode) return { tone: "danger", text: "Safe mode: restart the server" };
  const off = host.crashDisabled ?? [];
  if (off.length > 0) {
    const names = off.map(featureName).join(", ");
    return {
      tone: "warning",
      text: `${names} ${off.length === 1 ? "is" : "are"} off after a crash`,
    };
  }
  const { state, lastError } = host.gateway ?? {};
  if (!lastError) return null;
  return { tone: state === "failed" ? "danger" : "warning", text: `Gateway: ${lastError}` };
}

export const TONE_CLASS: Record<HostTrouble["tone"], string> = {
  warning: "text-[var(--warning)]",
  danger: "text-[var(--danger)]",
};

/** `Agents: confined (bubblewrap)`, in the server's own words; null for one that does not say. */
export const confinementSummary = (confinement: string | null | undefined): string | null =>
  confinement ? `Agents: ${confinement}` : null;

/** `Python: online and offline`, in the server's own words, with the reason when it is less; null for
 *  one that does not say. */
export const pythonSummary = (python: string | null | undefined): string | null =>
  python ? `Python: ${python}` : null;

/** `Gateway: not configured` for `unconfigured`/absent, else `Gateway: <state>` (spec §6.10). */
export function gatewaySummary(gateway: { state?: string | null } | undefined): string {
  const state = gateway?.state?.trim();
  if (!state || state === "unconfigured") return "Gateway: not configured";
  return `Gateway: ${state}`;
}
