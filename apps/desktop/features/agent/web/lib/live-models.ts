/**
 * The model chip's list, and the start's model, for a backend whose models come live
 * (`modelsSource: "live"`). One rule everywhere (`resolveModel`, `isModelEnabled` in
 * `@/lib/features/agent-backends`): the backend's list minus the models the user switched off, a
 * blank model being the first of those. The chat's current model is always kept in the chip (it
 * never shows a value it cannot list). Effort levels are the model's variants that Writer can
 * select (`EFFORT_LEVELS`); `none` and `minimal` are not offered.
 */
import {
  isModelOn,
  isProviderOff,
  loadBackendModels,
  resolveModel,
  selectableEfforts,
  settingList,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { useSettingsStore } from "@/stores/settings-store";
import type { AgentBackendDescriptor } from "./backends";
import { DEFAULT_MODEL_ID, type ModelChoice } from "./model-catalog";

export function liveModelChoices(
  models: readonly BackendModel[],
  disabled: readonly string[],
  opts: {
    currentModel?: string | null;
    sessionModel?: string | null;
    /** Models seen earlier: a current model the list no longer offers (a switched-off provider's)
     *  keeps its name and its off mark. */
    known?: ReadonlyMap<string, BackendModel>;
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
  const rows = models
    .filter((m) => on(m) || (m.available && m.id === opts.currentModel))
    .map(choice);
  // a model the list does not (or not yet) know: as last seen, else shown by its id
  for (const id of [opts.currentModel, opts.sessionModel]) {
    if (id && !rows.some((r) => r.id === id) && !models.some((m) => m.id === id)) {
      const seen = opts.known?.get(id);
      rows.push(
        seen ? choice(seen) : { id, label: id, value: id, supportsEffort: false, efforts: [] },
      );
    }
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

/** What a start sends as the model and effort. A blank model of a live backend is resolved here
 *  (the first enabled model of its list) and always passed; the effort is kept only when that
 *  model takes it. Throws when nothing is available, or when the model asked for is switched off
 *  (no start is made). Other backends: as is. */
export async function resolveStartModel(
  backend: AgentBackendDescriptor,
  choice: { model: string | null; effort: string | null },
): Promise<{ model: string | null; effort: string | null }> {
  if (backend.modelsSource !== "live") return choice;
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
        await loadBackendModels({ backendId: backend.id, models: backend.models })
      ).find((m) => m.id === slug);
      if (known && isProviderOff(known, offProviders)) {
        throw new Error(`The provider of ${slug} is switched off in ${where}`);
      }
    }
    return choice;
  }
  const models = await loadBackendModels({ backendId: backend.id, models: backend.models });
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
