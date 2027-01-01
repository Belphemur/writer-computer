import { useMemo, useRef } from "react";
import { DEFAULT_MODEL_ID, type ModelChoice } from "@features/agent/web/lib/model-ids";
import type { ChatId, ContextRef } from "@features/agent/web/lib/events";
import { useChatModel, useRemoteTakes } from "@features/agent/web/hooks/use-agent";
import { useSettingsStore } from "@/stores/settings-store";
import {
  resolveModel,
  stringList,
  withCustomModels,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { useBackendModels } from "@/hooks/use-backend-models";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import { liveModelChoices, modelRefusal } from "@features/agent/web/lib/live-models";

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

/** Why the chat's model cannot take a message with `refs` (`modelRefusal`), or null: the model the
 *  chat asks for, else the one its session runs, else the one a blank choice starts. The owner of a
 *  followed chat says it of its own model. */
export function useModelRefusal(chatId: ChatId, refs: readonly ContextRef[]): string | null {
  const { choice, sessionModel, backendId } = useChatModel(chatId);
  const backend = backendOrDefault(backendId);
  const { state } = useBackendModels(backend.modelsSource === "live" ? backend : null);
  const models = state.status === "ready" ? state.models : EMPTY;
  const disabled = useSettingList(backend.keys.disabledModels);
  const offProviders = useSettingList(backend.keys.disabledProviders);
  const takes = useRemoteTakes(chatId);
  const blank =
    backend.blankModel === "backend-default"
      ? DEFAULT_MODEL_ID
      : (resolveModel(models, disabled, null, offProviders)?.id ?? null);
  if (takes) {
    const has = (kind: ContextRef["kind"]) => refs.some((r) => r.kind === kind);
    return (has("image") && takes.noImages) || (has("document") && takes.noPdfs) || null;
  }
  return modelRefusal(models, choice.model ?? sessionModel ?? blank, refs);
}
