// Agent backends contributed by features (`agent.backends`, SPECs/opencode-backend-spec.md section
// 5 and SPECs/builtin-plugins-spec.md 6.5). The agent pane, its Settings tab and its model chip read
// this registry, so they name no backend (docs/consolidation.md: registry over per-case branches).
// Entries exist while the contributing feature is on; Claude is the pane's own built-in entry.
import type { ComponentType } from "react";
import { OwnedRegistry } from "@/lib/owned-registry";
import { isSwitchOn } from "@/lib/switches";

/** What a backend's program detection says (the agent's `AgentBinaryInfo` has these fields too). */
export interface DetectedProgram {
  found: boolean;
  /** `null` or absent: not found. */
  path?: string | null;
  /** `null` or absent: unknown. */
  version?: string | null;
  /** `null` or absent: unknown. */
  authenticated?: boolean | null;
  /** The backend's own verdict on the version (OpenCode's: it knows its pinned range); `null` or
   *  absent: not said, the descriptor's `minVersion` decides. */
  supported?: boolean | null;
  /** The oldest version the backend supports, when it says (shown with an unsupported version). */
  minVersion?: string | null;
  /** The backend refuses to start below `minVersion` (true), or only advises it (`null`, absent or
   *  false: "tested with"). Decides the words of the unsupported-version card. */
  minEnforced?: boolean | null;
  /** Why an enforced minimum refuses the version: older than it, or of a newer major than the
   *  backend was built for. The backend says it; the web compares nothing. */
  versionIssue?: "tooOld" | "newerMajor" | null;
}

/** The effort levels Writer can select (the wire's `Effort`): a backend's other levels (`none`,
 *  `minimal`) are not offered. */
export const EFFORT_LEVELS = ["low", "medium", "high", "xhigh", "max"] as const;
export const EFFORT_LABEL: Record<(typeof EFFORT_LEVELS)[number], string> = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra high",
  max: "Max",
};

/** The effort dropdown's rows: the agent's own default, then every level. A model offers a subset
 *  (`selectableEfforts`). */
export const EFFORT_OPTIONS: readonly { value: string; label: string }[] = [
  { value: "default", label: "Agent default" },
  ...EFFORT_LEVELS.map((value) => ({ value, label: EFFORT_LABEL[value] })),
];

/** The variants of a model that are in `EFFORT_LEVELS`, in the backend's order. */
export const selectableEfforts = (variants: readonly string[]): string[] =>
  variants.filter((v) => (EFFORT_LEVELS as readonly string[]).includes(v));

/** One model of a backend's live list, as the model chip and Settings need it. */
export interface BackendModel {
  /** What is stored as the chat's model and passed to the backend. */
  id: string;
  label: string;
  provider?: string;
  /** The provider's id (what a backend's list of switched-off providers holds). */
  providerId?: string;
  /** The effort levels the model takes, in the backend's order; empty: none. */
  variants: readonly string[];
  /** One short line about the model, when the backend says (Settings shows it under the name). */
  description?: string;
  /** The model an alias stands for right now (`opus` is `claude-opus-5-5`): what a session reports
   *  as running when this id was asked for. Absent: the id is the model. */
  resolvesTo?: string;
  /** A name the user added by hand that the backend does not list (still passed as the model). */
  custom?: boolean;
  /** False: the backend turned it off or retired it (never offered). */
  available: boolean;
  free?: boolean;
  /** What the models table shows, when the backend says (tokens; USD per 1M tokens). */
  context?: number | null;
  inputCost?: number | null;
  outputCost?: number | null;
  /** Reads images, reads PDFs. Absent: the backend does not say (such a file is sent). */
  image?: boolean;
  pdf?: boolean;
  tools?: boolean;
  reasoning?: boolean;
}

/** Items grouped by their provider's name, alphabetical; items with no provider are left out. The
 *  one grouping of the models table's tabs and the model chip's menu headers. */
export function groupByProvider<T extends { provider?: string }>(
  items: readonly T[],
): { provider: string; items: T[] }[] {
  const groups = new Map<string, T[]>();
  for (const it of items) {
    if (!it.provider) continue;
    const g = groups.get(it.provider);
    if (g) g.push(it);
    else groups.set(it.provider, [it]);
  }
  return [...groups]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([provider, list]) => ({ provider, items: list }));
}

/** Items in the order a model dropdown draws them: the ones with no provider first, then each
 *  provider's items, providers alphabetical (the order of `groupByProvider`). */
export function orderByProvider<T extends { provider?: string }>(items: readonly T[]): T[] {
  return [...items.filter((it) => !it.provider), ...groupByProvider(items).flatMap((g) => g.items)];
}

/** Does a row match what was typed in a search? The row's words (a model's provider and name, an
 *  MCP server's name and raw names), case-insensitive, blank matches all. The one rule of the
 *  models table and the MCP servers menu (a model dropdown ranks with the Dropdown's own filter). */
export const matchesQuery = (query: string, ...words: (string | undefined)[]): boolean => {
  const q = query.trim().toLowerCase();
  return (
    !q ||
    words
      .map((w) => w ?? "")
      .join(" ")
      .toLowerCase()
      .includes(q)
  );
};

/** A list setting as strings, blank entries left out (a value that is not a list is empty: the
 *  settings layer gives every list setting as a list, one entry or none included). The one list
 *  reader of the web: a backend's lists, the agent's tool rules. */
export const stringList = (value: unknown): string[] =>
  Array.isArray(value)
    ? value.filter((x): x is string => typeof x === "string" && x.trim() !== "")
    : [];

/** The one enabled rule: the backend has the model on and the user has not switched it off (the
 *  models are on unless listed, `src/lib/switches.ts`). */
export const isModelEnabled = (
  m: { id: string; available: boolean },
  disabled: readonly string[],
): boolean => m.available && isSwitchOn(disabled, m.id, true);

/** Whether the model's provider is in the stored list of switched-off providers. A provider that
 *  is off offers no model, whatever the server still lists (the list is refetched after the
 *  switch, but the chip must not wait for it). */
export const isProviderOff = (
  m: { providerId?: string },
  offProviders: readonly string[],
): boolean => !!m.providerId && !isSwitchOn(offProviders, m.providerId, true);

/** The one "model is on" rule (Settings, the models table, the chip and the start): enabled, and
 *  its provider not switched off (matched by provider id, never by name). */
export const isModelOn = (
  m: { id: string; available: boolean; providerId?: string },
  disabled: readonly string[],
  offProviders: readonly string[],
): boolean => isModelEnabled(m, disabled) && !isProviderOff(m, offProviders);

/** A list setting of the store by its key (a backend's optional key may be absent: empty). The
 *  one reader for the `disabledModels` and `disabledProviders` lists outside React. */
export const settingList = (settings: Record<string, unknown>, key: string | undefined): string[] =>
  key ? stringList(settings[key]) : [];

/** The one model resolver (Settings, the chip and the start): an explicit `model` is itself (null
 *  when the list does not know it); blank is the first model of the list that is on
 *  (`isModelOn`, so `offProviders` count). */
export function resolveModel<M extends { id: string; available: boolean; providerId?: string }>(
  models: readonly M[],
  disabled: readonly string[],
  model: string | null,
  offProviders: readonly string[] = [],
): M | null {
  return (
    (model
      ? models.find((m) => m.id === model)
      : models.find((m) => isModelOn(m, disabled, offProviders))) ?? null
  );
}

/** The settings keys neutral code reads for a chat of this backend. */
export interface BackendSettingKeys {
  binaryPath: string;
  model: string;
  effort: string;
  /** A list of model ids switched off (live-list backends). */
  disabledModels?: string;
  /** A list of provider ids switched off (live-list backends with providers). */
  disabledProviders?: string;
  /** A list of model names the user added that the backend does not list (a name that is passed
   *  as the model all the same). */
  customModels?: string;
  /** Tier name (`shared/agent-roles.json`) to the setting holding its model. */
  tiers: Record<string, string>;
}

export interface AgentBackendContribution {
  /** `<feature id>.<name>`. */
  id: string;
  /** The id Rust knows the backend by (`agent_start`'s `backend`, the chat note's `writer-chat-backend`). */
  backendId: string;
  label: string;
  /** The letter of its tile (Writer's own mark, never a vendor logo). */
  glyph: string;
  /** The program's name, for status text. */
  program: string;
  installUrl: string;
  keys: BackendSettingKeys;
  /** What the "sign in required" card says and the command it copies. */
  signIn: { hint: string; command: string };
  /** One short sentence added to the shell approval card, for what a shell command can reach
   *  through this backend (the card's own line is neutral and shared by every backend). */
  shellNote?: string;
  detect(binaryOverride: string | null): Promise<DetectedProgram>;
  /** The live list for the model chip and the models table, asked of the backend now; rejects when
   *  it cannot say. */
  models(): Promise<BackendModel[]>;
  /** The last list the backend gave, read without asking it (a backend whose program is slow to
   *  ask keeps it). Absent: the chip loads `models`. */
  known?(): Promise<BackendModel[]>;
  /** The body of the Settings > Agent tab (lazy; rendered inside the feature's error boundary). */
  settingsPanel: () => Promise<ComponentType>;
  /** The backend's tool table (`features/<id>/tools.json`, the shape of `shared/agent-tools/*.json`). */
  toolTable: unknown;
}

export type OwnedAgentBackend = AgentBackendContribution & { owner: string };

export const agentBackendContributions = new OwnedRegistry<OwnedAgentBackend>();

// ---------------------------------------------------------------------------------------------
// The one loader of a backend's live model list (the chip, the start and Settings share it)

type ModelSource = {
  backendId?: string;
  id?: string;
  /** Asks the backend (its server, or its program): the answer is the current list. */
  models?: () => Promise<BackendModel[]>;
  /** The last list the backend gave, read without asking it (Claude's kept in the app data).
   *  Absent: a passive reader has only `models`. */
  known?: () => Promise<BackendModel[]>;
};

const cache = new Map<string, Promise<BackendModel[]>>();
/** The one fetch of the backend that is running: a load and a refresh that find it share it, so a
 *  repeated trigger never starts a second one. */
const inflight = new Map<string, Promise<BackendModel[]>>();
/** The last list a fetch brought, kept when a later fetch fails (and for code outside React). */
const lastKnown = new Map<string, readonly BackendModel[]>();
/** Why the last fetch failed; cleared by the next success or by an invalidation. */
const failures = new Map<string, { message: string; at: number }>();
/** Backends whose first load found no known list and asked the backend once: never again from a
 *  passive reader, whatever the answer (only `refreshBackendModels` asks after that). */
const askedCold = new Set<string>();
/** How long a passive reader (a chip mounting) takes the last failure as the answer instead of
 *  starting another fetch: a server that cannot list its models is not asked again for every chat
 *  switched to. Retry, Re-detect and opening Settings (`refreshBackendModels`) and a start
 *  (`retryFailure`) always ask. */
const FAILURE_REUSE_MS = 30_000;
/** Readers that must load again (an invalidation, a fresh list), and readers that only re-render
 *  (a fetch started, a refresh failed). */
const invalidated = new Set<() => void>();
const changed = new Set<() => void>();

const keyOf = (b: ModelSource) => b.backendId ?? b.id ?? "";
const describeError = (e: unknown) => (e instanceof Error ? e.message : String(e));
const tell = (listeners: Set<() => void>) => {
  for (const listener of Array.from(listeners)) listener();
};

/** The one fetch that asks the backend. An empty list (a server still settling) is never kept; a
 *  failure keeps the last list and says why (`backendModelsFailure`). */
function fetchModels(key: string, models: () => Promise<BackendModel[]>): Promise<BackendModel[]> {
  const p = models();
  inflight.set(key, p);
  // an invalidation while it runs drops it from `inflight`: its answer is then stale and unused
  p.then(
    (list) => {
      if (inflight.get(key) !== p) return;
      inflight.delete(key);
      failures.delete(key);
      if (list.length === 0) {
        if (cache.get(key) === p) cache.delete(key);
      } else {
        lastKnown.set(key, list);
        cache.set(key, p);
      }
      tell(changed);
    },
    (e: unknown) => {
      if (inflight.get(key) !== p) return;
      inflight.delete(key);
      if (cache.get(key) === p) cache.delete(key);
      failures.set(key, { message: describeError(e), at: Date.now() });
      tell(changed);
    },
  );
  tell(changed);
  return p;
}

/** A backend that keeps its last list: read it (never asking the backend); with none known, ask
 *  once (the first launch after an update), and never again from here after a failure. The read
 *  is not a fetch (`inflight` is for asking): a refresh running meanwhile is not shared with it,
 *  so the last list shows at once. */
function readKnown(key: string, backend: ModelSource): Promise<BackendModel[]> {
  const p = (async () => {
    const list = await backend.known!();
    if (list.length > 0) return list;
    if (askedCold.has(key)) return [];
    askedCold.add(key);
    return refreshBackendModels(backend);
  })();
  cache.set(key, p);
  p.then(
    (list) => {
      if (cache.get(key) !== p) return;
      if (list.length === 0) cache.delete(key);
      else lastKnown.set(key, list);
      tell(changed);
    },
    () => cache.get(key) === p && cache.delete(key),
  );
  return p;
}

/** The backend's list for a passive reader (the model chip, a Settings page showing it): fetched
 *  once per session. An empty list (a server still settling) is not kept: the next call asks
 *  again; a failure is answered again for a few seconds, then asked again. A backend with a
 *  `known` list (Claude) is read from it and is never asked again after the first call found none.
 *  `retryFailure`: a caller that must have an answer now (a start) ignores the last failure. */
export function loadBackendModels(
  backend: ModelSource,
  opts: { retryFailure?: boolean } = {},
): Promise<BackendModel[]> {
  const key = keyOf(backend);
  if (!backend.models) return Promise.resolve([]);
  const kept = cache.get(key) ?? (backend.known ? undefined : inflight.get(key));
  if (kept) return kept;
  if (backend.known) return readKnown(key, backend);
  const failed = failures.get(key);
  if (!opts.retryFailure && failed && Date.now() - failed.at < FAILURE_REUSE_MS) {
    return Promise.reject(new Error(failed.message));
  }
  const p = fetchModels(key, backend.models);
  cache.set(key, p);
  return p;
}

/** Asks the backend for its list again (opening its Settings, Re-detect) while readers keep the
 *  last list: a fetch already running is the answer, never a second one. A fresh list replaces the
 *  cached one and the readers load it (told only when a list was kept: an empty answer starts no
 *  second fetch); a failure keeps the cached one and is `backendModelsFailure`. Resolves with the
 *  list, rejects with the failure. */
export function refreshBackendModels(backend: ModelSource): Promise<BackendModel[]> {
  const key = keyOf(backend);
  if (!backend.models) return Promise.resolve([]);
  const running = inflight.get(key);
  if (running) return running;
  const p = fetchModels(key, backend.models);
  void p.then(
    (list) => list.length > 0 && tell(invalidated),
    () => {}, // told through `backendModelsFailure`
  );
  return p;
}

/** The last list a backend gave, `[]` before the first (code outside React, which cannot wait). */
export const knownBackendModels = (backendId: string): readonly BackendModel[] =>
  lastKnown.get(backendId) ?? NONE;
const NONE: readonly BackendModel[] = [];

/** Why the backend's last fetch failed, or null. */
export const backendModelsFailure = (backendId: string): string | null =>
  failures.get(backendId)?.message ?? null;

/** Is a fetch of the backend's list running? */
export const isBackendModelsFetching = (backendId: string): boolean => inflight.has(backendId);

/** Forgets a backend's list (Retry, the backend says its models changed) and tells the readers. */
export function invalidateBackendModels(backendId: string): void {
  cache.delete(backendId);
  inflight.delete(backendId);
  lastKnown.delete(backendId);
  failures.delete(backendId);
  tell(invalidated);
}

/** Runs `listener` after any `invalidateBackendModels` (or a refresh that brought a new list). */
export function onBackendModelsInvalidated(listener: () => void): () => void {
  invalidated.add(listener);
  return () => void invalidated.delete(listener);
}

/** Runs `listener` when a fetch starts, ends or fails (to show it; nothing to load again). */
export function onBackendModelsChanged(listener: () => void): () => void {
  changed.add(listener);
  return () => void changed.delete(listener);
}

export const resetBackendModelsForTests = () => {
  askedCold.clear();
  cache.clear();
  inflight.clear();
  lastKnown.clear();
  failures.clear();
  invalidated.clear();
  changed.clear();
};

/** The list with the names the user added (`customModels`) after it, each as a model that takes
 *  every effort level: a name the backend lists is its own row, never a second one. */
export function withCustomModels(
  models: readonly BackendModel[],
  custom: readonly string[],
): BackendModel[] {
  const extra = custom
    .filter((id, i) => custom.indexOf(id) === i && !models.some((m) => m.id === id))
    .map((id): BackendModel => ({
      id,
      label: id,
      custom: true,
      variants: [...EFFORT_LEVELS],
      available: true,
    }));
  return [...models, ...extra];
}
