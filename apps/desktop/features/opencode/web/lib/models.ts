/**
 * The pure side of the models table: provider tabs, the Enabled and Free chips, search and the number
 * formats. The on rule is the shared `isModelOn`: a model is on unless its slug is in
 * `agent.opencode.disabled-models` (`switchedAfter` writes it) or its provider id is in
 * `agent.opencode.disabled-providers`, the server's own switch (`available`) first.
 */
import {
  groupByProvider,
  isModelOn,
  isProviderOff,
  matchesQuery,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { isSwitchOn, switchedAfter } from "@/lib/switches";
import type { OpencodeModel, ProviderRow } from "../ipc";

/** The providers present in the list or known to the server (an off one keeps its tab), by the name the server reports, in alphabetical order
 *  (the tab row of the table; the first tab, All, is not one of them). */
export const providerTabs = (
  models: readonly BackendModel[],
  providers: readonly ProviderEntry[] = [],
): string[] =>
  groupByProvider<{ provider?: string }>([
    ...models,
    ...providers.map((p) => ({ provider: p.name })),
  ]).map((g) => g.provider);

/** A provider of the server (`opencode_providers`): its id is what
 *  `agent.opencode.disabled-providers` stores, its name is the tab. */
export type ProviderEntry = Pick<ProviderRow, "id" | "name">;

/** Whether the tab of the provider named `name` is off: every server provider of that name is
 *  switched off (by id; two providers may share a name and so a tab). */
export const isProviderTabOff = (
  providers: readonly ProviderEntry[],
  disabled: readonly string[],
  name: string,
): boolean => {
  const same = providers.filter((p) => p.name === name);
  return same.length > 0 && same.every((p) => disabled.includes(p.id));
};

/** The selected provider when the list still has it, else `null` (All): a refreshed list that lost
 *  the provider falls back to All. */
export const resolveProvider = (
  selected: string | null,
  providers: readonly string[],
): string | null => (selected !== null && providers.includes(selected) ? selected : null);

/** The server's row as the shared backend model (the chip, the start and this table read one). */
export const toBackendModel = (m: OpencodeModel): BackendModel => ({
  id: m.id,
  label: m.name,
  provider: m.provider,
  providerId: m.providerId,
  variants: m.variants,
  available: m.available,
  free: m.free,
  context: m.context,
  inputCost: m.inputCost,
  outputCost: m.outputCost,
  image: m.image ?? undefined,
  pdf: m.pdf ?? undefined,
  tools: m.tools,
  reasoning: m.reasoning,
});

/** The rows of the table: the provider tab (`null` is All), the Enabled and Free chips and the
 *  search all narrow together. */
export function filterModels(
  models: readonly BackendModel[],
  opts: {
    provider: string | null;
    enabled: boolean;
    free: boolean;
    query: string;
    disabled: readonly string[];
    /** Provider ids switched off: their models are off whatever the model list says. */
    offProviders?: readonly string[];
  },
): BackendModel[] {
  return models.filter((m) => {
    if (opts.provider !== null && m.provider !== opts.provider) return false;
    if (opts.enabled && !isModelOn(m, opts.disabled, opts.offProviders ?? [])) return false;
    if (opts.free && !m.free) return false;
    return matchesQuery(opts.query, m.provider, m.label);
  });
}

/** Whether the model's switch can be used: the server has it and its provider is not off. */
export const canSwitch = (m: BackendModel, offProviders: readonly string[]): boolean =>
  m.available && !isProviderOff(m, offProviders);

/** What switching every row of the table `on` or off does: the models that would change (one the
 *  server turned off or whose provider is off cannot be switched, so it is not counted) and the
 *  one list `agent.opencode.disabled-models` after it (`switchedAfter` per model, written once). */
export function bulkSwitch(
  rows: readonly BackendModel[],
  disabled: readonly string[],
  offProviders: readonly string[],
  on: boolean,
): { count: number; next: string[] } {
  const changing = rows.filter(
    (m) => canSwitch(m, offProviders) && isSwitchOn(disabled, m.id, true) !== on,
  );
  return {
    count: changing.length,
    next: changing.reduce((list, m) => switchedAfter(list, m.id, on, true), [...disabled]),
  };
}

/** `$0.30` per million tokens, `Free`, or `-` when the server gave no price. */
export function formatCost(cost: number | null, free: boolean): string {
  if (free) return "Free";
  if (cost === null) return "-";
  return `$${cost.toFixed(2)}`;
}

/** `200K` or `1M` tokens; `-` when unknown. */
export function formatContext(tokens: number | null): string {
  if (tokens === null) return "-";
  if (tokens >= 1_000_000) return `${+(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1000) return `${Math.round(tokens / 1000)}K`;
  return String(tokens);
}
