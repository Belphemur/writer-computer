/**
 * The model chip's list, and the start's model, for a backend whose models come live
 * (`modelsSource: "live"`: Claude's from the CLI, OpenCode's from its server). One rule everywhere
 * (`resolveModel`, `isModelEnabled` in `@/lib/features/agent-backends`): the backend's list minus
 * the models the user switched off, a blank model being the backend's own default (`blankModel`:
 * Claude, whose list may describe it in a `default` row) or the first of those. The chat's current
 * model is always kept in the chip (it never shows a value it cannot list). Effort levels are the
 * model's variants that Writer can select (`EFFORT_LEVELS`); `none` and `minimal` are not offered.
 */
import {
  isModelOn,
  isProviderOff,
  knownBackendModels,
  loadBackendModels,
  resolveModel,
  selectableEfforts,
  settingList,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { useSettingsStore } from "@/stores/settings-store";
import type { AgentBackendDescriptor } from "./backends";
import { cannotRead, isChatFileRef } from "./chat-files";
import type { ContextRef } from "./events";
import { DEFAULT_MODEL_ID, type ModelChoice } from "./model-ids";

/** The reported id of a running model without a context-size mark (`claude-opus-5-5[1m]`). */
const bare = (id: string) => id.replace(/\[[^\]]*\]$/, "");

/** Does asking for `alias` run `id`? The alias is `id`, or the list says the alias resolves to it
 *  (`opus` resolves to `claude-opus-5-5`). Never a guess from the names. */
export function aliasCovers(models: readonly BackendModel[], alias: string, id: string): boolean {
  return alias === id || models.find((m) => m.id === alias)?.resolvesTo === bare(id);
}

/** The effort levels the model `id` of the list offers (Writer's `EFFORT_LEVELS` among its
 *  variants), or null when the list does not describe it (a name the user typed): any is tried.
 *  A full id the CLI reported (`claude-opus-5-5`) is the model of the alias that resolves to it
 *  (`modelOfId`), so a restored chat keeps that model's limits. */
export function effortLevelsOf(models: readonly BackendModel[], id: string): string[] | null {
  const m = modelOfId(models, id);
  return m ? selectableEfforts(m.variants) : null;
}

/** The effort a start sends: `effort` when the model `id` of the list takes it, else none. A model
 *  the list does not describe (a name the user typed) or a list not known yet takes any. The one
 *  rule of the start and of Settings' default effort (it shows what will be sent). */
export function effortFor(
  models: readonly BackendModel[],
  id: string,
  effort: string | null,
): string | null {
  if (!effort) return null;
  const levels = effortLevelsOf(models, id);
  return levels === null || levels.includes(effort) ? effort : null;
}

/** The model of the list a running id belongs to: the id itself, else an alias that resolves to
 *  it (the `default` row is not one: it resolves to whatever the others do). */
export function modelOfId(models: readonly BackendModel[], id: string): BackendModel | undefined {
  const running = bare(id);
  return (
    models.find((m) => m.id === id) ??
    models.find((m) => m.id !== DEFAULT_MODEL_ID && m.resolvesTo === running)
  );
}

/** Why the model `running` cannot take a message with `refs`, or null. Only a "no" of the list
 *  refuses: a model it does not have, or says nothing of, gets the file. `running` can carry its
 *  effort (`<id>#<level>`). Twin of `files::refuse_unreadable` in Rust, which has the last word. */
export function modelRefusal(
  models: readonly BackendModel[],
  running: string | null,
  refs: readonly ContextRef[],
): string | null {
  if (!running) return null;
  const model = modelOfId(models, running) ?? modelOfId(models, running.split("#")[0]!);
  if (!model) return null;
  const reads = { image: model.image, document: model.pdf };
  const refused = refs.filter(isChatFileRef).find((r) => reads[r.kind] === false);
  return refused ? cannotRead(model.label, refused.kind) : null;
}

export function liveModelChoices(
  models: readonly BackendModel[],
  disabled: readonly string[],
  opts: {
    currentModel?: string | null;
    sessionModel?: string | null;
    /** Models seen earlier: a current model the list no longer offers (a switched-off provider's)
     *  keeps its name and its off mark. */
    known?: ReadonlyMap<string, BackendModel>;
    /** The backend's own default has a `default` row in the list (it is the Default choice, not a
     *  second one). */
    ownDefault?: boolean;
  } = {},
  offProviders: readonly string[] = [],
): ModelChoice[] {
  const on = (m: BackendModel) => isModelOn(m, disabled, offProviders);
  const choice = (m: BackendModel): ModelChoice => {
    const efforts = selectableEfforts(m.variants);
    return {
      ...(on(m) ? {} : { off: true }),
      id: m.id,
      label: m.provider ? `${m.label} (${m.provider})` : m.label,
      value: m.id,
      provider: m.provider,
      name: m.label,
      supportsEffort: efforts.length > 0,
      efforts,
    };
  };
  const ownDefault = opts.ownDefault === true;
  const own = ownDefault ? models.find((m) => m.id === DEFAULT_MODEL_ID) : undefined;
  const listed = ownDefault ? models.filter((m) => m.id !== DEFAULT_MODEL_ID) : models;
  const rows = listed
    .filter((m) => on(m) || (m.available && m.id === opts.currentModel))
    .map(choice);
  // a model the list does not (or not yet) know: as last seen, else the alias that runs it, else
  // shown by its id
  for (const id of [opts.currentModel, opts.sessionModel]) {
    if (id && !rows.some((r) => r.id === id) && !models.some((m) => m.id === id)) {
      const seen = opts.known?.get(id);
      const alias = ownDefault ? modelOfId(listed, id) : undefined;
      rows.push(
        seen
          ? choice(seen)
          : alias
            ? { ...choice(alias), id, value: id }
            : ownDefault
              ? // not described: it may take any effort, as a name the user typed does
                { id, label: id, value: id, supportsEffort: true }
              : { id, label: id, value: id, supportsEffort: false, efforts: [] },
      );
    }
  }
  if (ownDefault) {
    // the backend's own default: described by its `default` row, else not at all (any effort)
    const efforts = own ? selectableEfforts(own.variants) : undefined;
    return [
      {
        id: DEFAULT_MODEL_ID,
        label: own?.label ?? "Default",
        value: null,
        supportsEffort: efforts ? efforts.length > 0 : true,
        ...(efforts ? { efforts } : {}),
      },
      ...rows,
    ];
  }
  // blank means the backend's own first pick: its levels are that model's
  const first = resolveModel(models, disabled, null, offProviders);
  const efforts = first ? selectableEfforts(first.variants) : [];
  return [
    {
      id: DEFAULT_MODEL_ID,
      label: "Default",
      value: null,
      supportsEffort: efforts.length > 0,
      efforts,
    },
    ...rows,
  ];
}

/** What a start sends as the model and effort. A blank model of a live backend with no default of
 *  its own is resolved here (the first enabled model of its list) and always passed; the effort is
 *  kept only when that model takes it. Throws when nothing is available, or when the model asked
 *  for is switched off (no start is made). A backend whose blank is its own default (Claude) keeps
 *  its model as is and drops an effort the last list known says the model does not take, with no
 *  wait on any list: the start never waits on the CLI. A start asks the backend again when its
 *  last answer was a failure (`retryFailure`). */
export async function resolveStartModel(
  backend: AgentBackendDescriptor,
  choice: { model: string | null; effort: string | null },
): Promise<{ model: string | null; effort: string | null }> {
  if (backend.modelsSource !== "live") return choice;
  if (backend.blankModel === "backend-default") {
    const known = knownBackendModels(backend.id);
    return {
      model: choice.model,
      effort: effortFor(known, choice.model ?? DEFAULT_MODEL_ID, choice.effort),
    };
  }
  const { settings } = useSettingsStore.getState();
  const disabled = settingList(settings, backend.keys.disabledModels);
  const offProviders = settingList(settings, backend.keys.disabledProviders);
  const where = `Settings > Agent > ${backend.label}`;
  if (choice.model) {
    // the user chose it (the chip, the chat note or Settings): a model they switched off, or one
    // of a provider they switched off, is refused and said so, never swapped for another one
    // (Rust refuses the same way)
    const slug = choice.model.split("#")[0]!;
    if (disabled.includes(slug)) throw new Error(`The model ${slug} is switched off in ${where}`);
    if (offProviders.length > 0) {
      const known = (
        await loadBackendModels(
          { backendId: backend.id, models: backend.models },
          { retryFailure: true },
        )
      ).find((m) => m.id === slug);
      if (known && isProviderOff(known, offProviders)) {
        throw new Error(`The provider of ${slug} is switched off in ${where}`);
      }
    }
    return choice;
  }
  const models = await loadBackendModels(
    { backendId: backend.id, models: backend.models },
    { retryFailure: true },
  );
  const model = resolveModel(models, disabled, null, offProviders);
  if (!model) {
    throw new Error(`No ${backend.label} model is available. Turn one on in Settings > Agent.`);
  }
  const levels = selectableEfforts(model.variants);
  return {
    model: model.id,
    effort: choice.effort && levels.includes(choice.effort) ? choice.effort : null,
  };
}
