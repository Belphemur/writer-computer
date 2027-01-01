/**
 * The agent backends the pane can use (spec "Other backends"): Claude is the built-in entry, the
 * contributed ones come from the `agent.backends` point (`@/lib/features/agent-backends`, while
 * their feature is on) and Codex stays "coming soon". Everything backend-specific the neutral code
 * needs (settings keys, program name, detection, model list, tool table) is on the descriptor, so a
 * new backend is a contribution, never a branch here. Rust keeps its own `backend` id (`events.ts`).
 */
import { useMemo } from "react";
import { useRegistryItems } from "@/hooks/use-registry-items";
import {
  agentBackendContributions,
  EFFORT_LEVELS,
  type AgentBackendContribution,
  type BackendModel,
  type BackendSettingKeys,
  type DetectedProgram,
  type OwnedAgentBackend,
} from "@/lib/features/agent-backends";
import type { AgentBinaryInfo, AgentModel } from "./events";
import backendsSpec from "@shared/agent-backends.json";
import { claudeTierSettingKey, AGENT_TIERS } from "./agent-roles";
import { createTauriAgentClient, createTauriModelsClient, type AgentClient } from "./client";

export type BackendGlyph = string;

export type AgentBackendDescriptor = {
  id: string;
  label: string;
  /** The product the program belongs to, for sentences ("Claude Code"). */
  product: string;
  /** `claude` draws the spark, anything else a tile with this letter. */
  glyph: BackendGlyph;
  /** `coming-soon` backends render as disabled pills and never reach the runner. */
  status: "available" | "coming-soon";
  /** The program's name, for status text. */
  program: string;
  installUrl: string | null;
  /** Oldest version verified against Writer's protocol mapper; null where the backend's detection
   *  says it (`DetectedProgram.supported` / `minVersion`). */
  minVersion: string | null;
  keys: BackendSettingKeys;
  /** What the "sign in required" card says and the command it copies. */
  signIn: { hint: string; command: string };
  /** Added to the shell approval card after its neutral line. */
  shellNote?: string;
  /** Where its model list comes from: the program or its server says (`live`), or there is none. */
  modelsSource: "live" | "none";
  /** What a chat with no model chosen runs: the backend's own default (Claude: no `--model`; the
   *  list may carry a `default` row that describes it) or the first model of the list that is on. */
  blankModel: "backend-default" | "first-listed";
  /** Is the chat id also the backend's session id (Claude's `--session-id`)? Else the id is the
   *  backend's own (`ses_...`) and a chat that never started one has none to resume. */
  chatIdIsSession: boolean;
  /** Does a changed effort restart the session (Claude) or apply live? */
  effortRestarts: boolean;
  /** Absent (Claude): the agent's own `agent_detect_binary`. */
  detect?: AgentBackendContribution["detect"];
  models?: AgentBackendContribution["models"];
  known?: AgentBackendContribution["known"];
  settingsPanel?: AgentBackendContribution["settingsPanel"];
  toolTable?: unknown;
  /** The feature that contributed it (error boundary of its panel). */
  owner?: string;
};

/** The built-in Claude backend's own id, independent of which backend is the default. */
export const CLAUDE_BACKEND_ID = "claude";

/** The backend a chat without a choice uses (shared with the Rust fold via `agent-backends.json`). */
export const DEFAULT_BACKEND_ID: string = backendsSpec.defaultBackendId;

/** The backend ids whose chat id doubles as the CLI session id (shared with the Rust fold). */
export const SESSION_BACKEND_IDS: ReadonlySet<string> = new Set(backendsSpec.sessionBackendIds);

/** What a blank model means to a backend (shared with the headless host's start). */
const blankModelOf = (id: string): AgentBackendDescriptor["blankModel"] =>
  backendsSpec.ownDefaultModelIds.includes(id) ? "backend-default" : "first-listed";

/** Claude's model as the shared list row: the effort levels it names, else all of them when it
 *  says it takes effort, else none (an absent `supportsEffort` is no). */
export const claudeModelRow = (m: AgentModel): BackendModel => ({
  id: m.id,
  label: m.label,
  description: m.description ?? undefined,
  resolvesTo: m.resolvesTo ?? undefined,
  image: m.images ?? undefined,
  pdf: m.pdfs ?? undefined,
  variants: !m.supportsEffort
    ? []
    : m.effortLevels.length > 0
      ? m.effortLevels
      : [...EFFORT_LEVELS],
  available: true,
});

/** Claude's own list, asked of the CLI now (`agent_list_models`: one `initialize`, no turn; Rust
 *  keeps the answer). Only Settings asks (opening it, Retry, Re-detect), and the first launch with
 *  no list known. Rejects with why it could not, or when the answer is not a list. */
async function listClaudeModels(): Promise<BackendModel[]> {
  const rows = await createTauriModelsClient().listModels({ backend: null });
  if (!Array.isArray(rows)) throw new Error("Claude gave no model list");
  return rows.map(claudeModelRow);
}

/** Claude's last list, read from Writer's app data (`agent_known_models`): never runs the CLI.
 *  Empty when Writer never had one. */
async function knownClaudeModels(): Promise<BackendModel[]> {
  const rows = await createTauriModelsClient().knownModels({ backend: null });
  return Array.isArray(rows) ? rows.map(claudeModelRow) : [];
}

const CLAUDE: AgentBackendDescriptor = {
  id: CLAUDE_BACKEND_ID,
  label: "Claude",
  product: backendsSpec.claudeName,
  glyph: "claude",
  status: "available",
  program: "claude",
  installUrl: "https://code.claude.com/docs/en/quickstart",
  minVersion: "2.1.325",
  signIn: { hint: "Run `claude` in a terminal and type /login, then retry.", command: "claude" },
  keys: {
    ...backendsSpec.claudeKeys,
    disabledModels: "agent.claude.disabled-models",
    customModels: "agent.claude.custom-models",
    tiers: Object.fromEntries(AGENT_TIERS.map((t) => [t, claudeTierSettingKey(t)])),
  },
  modelsSource: "live",
  blankModel: blankModelOf(CLAUDE_BACKEND_ID),
  models: listClaudeModels,
  known: knownClaudeModels,
  chatIdIsSession: SESSION_BACKEND_IDS.has(CLAUDE_BACKEND_ID),
  effortRestarts: true,
};

const CODEX: AgentBackendDescriptor = {
  id: "codex",
  label: "Codex",
  product: "Codex",
  glyph: "X",
  status: "coming-soon",
  program: "codex",
  installUrl: null,
  minVersion: null,
  signIn: { hint: "", command: "codex" },
  keys: { ...CLAUDE.keys, tiers: {} },
  modelsSource: "none",
  blankModel: blankModelOf("codex"),
  chatIdIsSession: SESSION_BACKEND_IDS.has("codex"),
  effortRestarts: false,
};

const fromContribution = (c: OwnedAgentBackend): AgentBackendDescriptor => ({
  id: c.backendId,
  label: c.label,
  product: c.label,
  glyph: c.glyph,
  status: "available",
  program: c.program,
  installUrl: c.installUrl,
  minVersion: null,
  keys: c.keys,
  signIn: c.signIn,
  shellNote: c.shellNote,
  modelsSource: "live",
  blankModel: blankModelOf(c.backendId),
  chatIdIsSession: SESSION_BACKEND_IDS.has(c.backendId),
  effortRestarts: false,
  detect: c.detect,
  models: c.models,
  known: c.known,
  settingsPanel: c.settingsPanel,
  toolTable: c.toolTable,
  owner: c.owner,
});

const built = new WeakMap<OwnedAgentBackend, AgentBackendDescriptor>();
const descriptorOf = (c: OwnedAgentBackend) => {
  let d = built.get(c);
  if (!d) built.set(c, (d = fromContribution(c)));
  return d;
};

const assemble = (items: readonly OwnedAgentBackend[]): AgentBackendDescriptor[] => [
  CLAUDE,
  ...items.map(descriptorOf),
  CODEX,
];

/** Every backend, now: Claude, the registered ones, then the "coming soon" ones. */
export const listBackends = (): AgentBackendDescriptor[] =>
  assemble(agentBackendContributions.list());

/** The same list, re-read when a feature is turned on or off. */
export function useBackends(): AgentBackendDescriptor[] {
  const items = useRegistryItems(agentBackendContributions);
  return useMemo(() => assemble(items), [items]);
}

export function backendById(id: string): AgentBackendDescriptor | undefined {
  return listBackends().find((b) => b.id === id);
}

/** The descriptor whose keys a chat of backend `id` reads; unknown (its feature is off): Claude's,
 *  and the start is rejected by Rust with the reason. */
export const backendOrDefault = (id: string | null | undefined): AgentBackendDescriptor =>
  (id ? backendById(id) : undefined) ?? CLAUDE;

/** Does a chat of backend `id` start with its chat id as the session id? An unknown backend (its
 *  feature is off) has no such session: its notes resume only by the id they stored. */
export const chatIdIsSession = (id: string | null | undefined): boolean =>
  (id ? backendById(id)?.chatIdIsSession : undefined) ?? false;

const detecting = new Map<string, Promise<DetectedProgram>>();

/** Program detection through the descriptor; a backend with no `detect` of its own (Claude) uses
 *  the agent's `agent_detect_binary` through `client`. A call for the same program while one is
 *  running shares it (the pane, Settings and the usability check all ask at startup). */
export function detectBackend(
  backend: AgentBackendDescriptor,
  binaryOverride: string | null,
  client: Pick<AgentClient, "detectBinary"> = createTauriAgentClient(),
): Promise<DetectedProgram> {
  const key = `${backend.id}\0${binaryOverride ?? ""}`;
  let p = detecting.get(key);
  if (!p) {
    p = detectOnce(backend, binaryOverride, client).finally(() => detecting.delete(key));
    detecting.set(key, p);
  }
  return p;
}

async function detectOnce(
  backend: AgentBackendDescriptor,
  binaryOverride: string | null,
  client: Pick<AgentClient, "detectBinary"> = createTauriAgentClient(),
): Promise<DetectedProgram> {
  if (backend.status !== "available") {
    return Promise.reject(new Error(`${backend.label} cannot be detected`));
  }
  return backend.detect ? backend.detect(binaryOverride) : client.detectBinary({ binaryOverride });
}

export type { BackendModel, DetectedProgram };

/** `2.1.325 (Claude Code)` or `2.1.325` to [2, 1, 325]; null when there is no version. */
export function parseVersion(text: string | null | undefined): number[] | null {
  const m = /(\d+)\.(\d+)\.(\d+)/.exec(text ?? "");
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

export function compareVersions(a: number[], b: number[]): number {
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
  return 0;
}

/** The detection result; `authenticated` is reported by the backend (`null` = unknown). */
export type DetectedBinary = DetectedProgram | AgentBinaryInfo;

export type BackendStatus =
  | { kind: "checking" }
  | { kind: "ready"; path: string; version: string | null }
  | { kind: "not-found" }
  | { kind: "needs-sign-in"; path: string }
  | {
      kind: "unsupported-version";
      path: string;
      version: string;
      minVersion: string;
      /** The backend refuses to start on it (else the minimum is advice). */
      enforced: boolean;
      /** Why it refuses, when it says. */
      issue: NonNullable<DetectedProgram["versionIssue"]> | null;
    }
  | { kind: "error"; message: string };

/** One pure function from a detection result to the badge. */
export function deriveBackendStatus(
  backend: Pick<AgentBackendDescriptor, "minVersion">,
  info: DetectedBinary | null,
  error: string | null,
): BackendStatus {
  if (error) return { kind: "error", message: error };
  if (!info) return { kind: "checking" };
  if (!info.found || !info.path) return { kind: "not-found" };
  // the backend's own verdict wins; without one the descriptor's oldest version decides
  const said = info.supported;
  const have = parseVersion(info.version);
  const min = parseVersion(info.minVersion || backend.minVersion);
  const unsupported =
    typeof said === "boolean" ? !said : have && min ? compareVersions(have, min) < 0 : false;
  if (unsupported) {
    return {
      kind: "unsupported-version",
      path: info.path,
      // as the backend reported it (a pre-release keeps its suffix), the first word only
      version: info.version?.trim().split(/\s+/)[0]?.replace(/^v/, "") || "unknown",
      minVersion: min?.join(".") ?? "",
      // only a backend's own detection says it (the CLI probe's shape has no such field)
      enforced: "minEnforced" in info && info.minEnforced === true,
      issue: ("versionIssue" in info && info.versionIssue) || null,
    };
  }
  if (info.authenticated === false) return { kind: "needs-sign-in", path: info.path ?? null };
  return { kind: "ready", path: info.path ?? null, version: info.version ?? null };
}
