import { useMemo, useRef } from "react";
import type { ModelChoice } from "@features/agent/web/lib/model-ids";
import { useSettingsStore } from "@/stores/settings-store";
import { stringList, withCustomModels, type BackendModel } from "@/lib/features/agent-backends";
import { useBackendModels } from "@/hooks/use-backend-models";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import { liveModelChoices } from "@features/agent/web/lib/live-models";

const EMPTY: BackendModel[] = [];

/** A list setting (`stringList`) by its key, re-read when it changes; no key: empty. */
export function useSettingList(key: string | undefined): string[] {
  const stored = useSettingsStore((s) => (key ? s.settings[key] : undefined));
  return useMemo(() => stringList(stored), [stored]);
}

/** The models the chip lists for a chat of backend `backendId`: the live list of its backend (the
 *  CLI's for Claude, the server's for OpenCode, through the one cached loader: the last list known
 *  shows at once and is never blocked on a refresh), minus the models its settings switched off,
 *  plus the names the user added. The chat's current model is always listed. */
export function useChatModelChoices(
  backendId: string,
  opts: { currentModel?: string | null; sessionModel?: string | null } = {},
): ModelChoice[] {
  const backend = backendOrDefault(backendId);
  const live = backend.modelsSource === "live";
  const { state } = useBackendModels(live ? backend : null);
  const listed = state.status === "ready" ? state.models : EMPTY;
  const disabled = useSettingList(backend.keys.disabledModels);
  const offProviders = useSettingList(backend.keys.disabledProviders);
  const custom = useSettingList(backend.keys.customModels);
  const models = useMemo(() => withCustomModels(listed, custom), [listed, custom]);
  // every model seen, by id: the current model of a provider just switched off is no longer listed
  const known = useRef(new Map<string, BackendModel>());
  const { currentModel, sessionModel } = opts;
  const ownDefault = backend.blankModel === "backend-default";
  return useMemo(() => {
    if (!live) return [];
    for (const m of models) known.current.set(m.id, m);
    return liveModelChoices(
      models,
      disabled,
      { currentModel, sessionModel, known: known.current, ownDefault },
      offProviders,
    );
  }, [live, models, disabled, offProviders, currentModel, sessionModel, ownDefault]);
}
