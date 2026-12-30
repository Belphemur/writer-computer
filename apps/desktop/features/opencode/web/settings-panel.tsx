import { useCallback, useEffect, useMemo, useState } from "react";
import { BUTTON } from "@/components/rule-list";
import { useAllSettings, useSetSetting } from "@/hooks/use-settings";
import { useSettingsStore } from "@/stores/settings-store";
import { switchedAfter } from "@/lib/switches";
import { Dropdown, type DropdownOption } from "@/components/dropdown/dropdown";
import { SelectRow } from "@/components/settings-panel/select-row";
import {
  agentBackendContributions,
  EFFORT_OPTIONS,
  isModelOn,
  orderByProvider,
  resolveModel,
  selectableEfforts,
  stringList,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { useBackendModels } from "@/hooks/use-backend-models";
import { useRegistryItems } from "@/hooks/use-registry-items";
import { OPENCODE_BACKEND_ID, OPENCODE_KEYS } from "./keys";
import {
  providers as loadProviders,
  reconfigure,
  status,
  type GlobalConfig,
  type ProviderRow,
} from "./ipc";
import { ModelsTable } from "./models-table";
import { SavedRules } from "./saved-rules";

/** The one line shown when Writer runs OpenCode without the user's own config, by why. */
const CONFIG_SKIPPED: Record<Exclude<GlobalConfig, "loaded">, string> = {
  "skipped-mcp-policy":
    "Your OpenCode config sets an MCP policy, so Writer uses its own config only.",
  "skipped-slow": "Your OpenCode config took too long to load, so Writer uses its own config only.",
  "skipped-on-server": "Writer uses its own OpenCode config only on a server.",
};

const describe = (e: unknown) => (e instanceof Error ? e.message : String(e));

const text = (v: unknown): string => (typeof v === "string" ? v.trim() : "");
const labelOf = (key: string, fallback: string) =>
  SETTINGS_SCHEMA.find((d) => d.key === key)?.label ?? fallback;

/** A dropdown of the enabled models, a header per provider; `blank` is the entry for the empty value. A stored model the
 *  list does not offer (switched off, retired) stays visible so the row never lies. */
function ModelSelect({
  label,
  blank,
  value,
  models,
  disabled,
  offProviders,
  onChange,
}: {
  label: string;
  blank: string;
  value: string;
  models: readonly BackendModel[];
  disabled: readonly string[];
  /** Provider ids switched off (`agent.opencode.disabled-providers`): none of their models is offered. */
  offProviders: readonly string[];
  onChange: (value: string) => void;
}) {
  const options = useMemo(() => {
    const offered = models.filter((m) => isModelOn(m, disabled, offProviders));
    const rows: DropdownOption[] = orderByProvider(offered).map((m) => ({
      value: m.id,
      label: m.label,
      group: m.provider,
    }));
    if (value && !offered.some((m) => m.id === value)) rows.unshift({ value, label: value });
    return rows;
  }, [models, disabled, offProviders, value]);
  const pinned = useMemo(() => [{ value: "", label: blank }], [blank]);
  return (
    <Dropdown
      ariaLabel={label}
      value={value}
      pinned={pinned}
      options={options}
      onChange={onChange}
    />
  );
}

/** The body of Settings > Agent > OpenCode: what applies of the user's own config, the default model
 *  and effort, the tier models, the models table (with a switch per provider) and the saved
 *  permission rules. The status card above it is the pane's own. */
export function OpencodeSettingsPanel() {
  const settings = useAllSettings();
  const setSetting = useSetSetting();
  // the same loader the chip and the start read: one cached answer, Retry forgets it for all
  const backend = useRegistryItems(agentBackendContributions).find(
    (b) => b.backendId === OPENCODE_BACKEND_ID,
  );
  const { state, reload, refresh, failure } = useBackendModels(backend ?? null, {
    refreshOnMount: true,
  });
  const disabledStored = settings[OPENCODE_KEYS.disabledModels];
  const disabled = useMemo(() => stringList(disabledStored), [disabledStored]);
  const model = text(settings[OPENCODE_KEYS.model]);
  const effort = text(settings[OPENCODE_KEYS.effort]) || "default";
  const models = state.status === "ready" ? state.models : [];
  const disabledProvidersStored = settings[OPENCODE_KEYS.disabledProviders];
  const disabledProviders = useMemo(
    () => stringList(disabledProvidersStored),
    [disabledProvidersStored],
  );
  const binaryPath = text(settings[OPENCODE_KEYS.binaryPath]);
  const [providers, setProviders] = useState<readonly ProviderRow[]>([]);
  const [providerError, setProviderError] = useState<string | null>(null);
  const [globalConfig, setGlobalConfig] = useState<GlobalConfig | null>(null);
  const ready = state.status === "ready";
  // the tabs come from the server (its providers plus the switched-off ones); the server is up once
  // the models loaded, which is also when its config state is known
  useEffect(() => {
    if (!ready) return;
    let cancelled = false;
    loadProviders().then(
      (rows) => !cancelled && setProviders(rows),
      (e: unknown) => !cancelled && setProviderError(describe(e)),
    );
    return () => {
      cancelled = true;
    };
  }, [ready, state]);
  useEffect(() => {
    if (!ready) return;
    let cancelled = false;
    status(binaryPath || null).then(
      (s) => !cancelled && setGlobalConfig(s.globalConfig ?? null),
      () => {}, // the status card above already says why a program is unusable
    );
    return () => {
      cancelled = true;
    };
  }, [ready, binaryPath]);
  const switchProvider = useCallback(
    async (id: string, on: boolean) => {
      // read at the click: two quick clicks each start from the list the other left
      const list = stringList(
        useSettingsStore.getState().settings[OPENCODE_KEYS.disabledProviders],
      );
      setProviderError(null);
      try {
        await setSetting(OPENCODE_KEYS.disabledProviders, switchedAfter(list, id, on, true));
        await reconfigure();
        reload(); // the models come or go; the new list is read again, and the providers with it
      } catch (e) {
        setProviderError(describe(e));
        try {
          setProviders(await loadProviders()); // nothing reloaded: show what is in force
        } catch (e2) {
          setProviderError(describe(e2));
        }
      }
    },
    [setSetting, reload],
  );
  // blank means the first enabled model of the list
  const effective = resolveModel(models, disabled, model || null);
  const levels = selectableEfforts(effective?.variants ?? []);
  const effortOptions = EFFORT_OPTIONS.filter(
    (o) => o.value === "default" || levels.includes(o.value),
  );

  return (
    <div data-opencode-panel>
      <p className="border-t border-[var(--line-subtler)] px-4 py-3 text-[13px] text-[var(--text-muted)]">
        Your global OpenCode config, plugins and instructions apply. Its MCP servers stay off until
        you switch them on below. Global permission allows do not apply here.
      </p>
      {globalConfig && globalConfig !== "loaded" && (
        <p data-opencode-config-skipped className="px-4 pb-3 text-[13px] text-[var(--text-muted)]">
          {CONFIG_SKIPPED[globalConfig]}
        </p>
      )}
      {state.status === "loading" && (
        <p
          role="status"
          data-opencode-loading
          className="px-4 pb-3 text-[13px] text-[var(--text-muted)]"
        >
          Loading models…
        </p>
      )}
      {(state.status === "error" || failure) && (
        // no list at all (Retry forgets everything) or a list kept after a refresh that failed
        // (Retry asks again; the rows stay)
        <div role="alert" data-opencode-error className="flex items-center gap-3 px-4 pb-3">
          <span className="min-w-0 flex-1 break-words text-[13px] text-[var(--danger)]">
            Could not load models: {state.status === "error" ? state.message : failure}
          </span>
          <button
            type="button"
            className={BUTTON}
            onClick={state.status === "error" ? reload : refresh}
          >
            Retry
          </button>
        </div>
      )}
      <SelectRow title={labelOf(OPENCODE_KEYS.model, "Model")} description="">
        <ModelSelect
          label="Default model"
          blank="First enabled"
          value={model}
          models={models}
          disabled={disabled}
          offProviders={disabledProviders}
          onChange={(v) => void setSetting(OPENCODE_KEYS.model, v)}
        />
      </SelectRow>
      <SelectRow title={labelOf(OPENCODE_KEYS.effort, "Effort")} description="">
        <Dropdown
          ariaLabel="Default effort"
          disabled={levels.length === 0}
          value={levels.includes(effort) ? effort : "default"}
          options={effortOptions}
          onChange={(level) => void setSetting(OPENCODE_KEYS.effort, level)}
        />
      </SelectRow>
      {Object.entries(OPENCODE_KEYS.tiers).map(([tier, key]) => (
        <SelectRow key={tier} title={labelOf(key, tier)} description="">
          <div data-opencode-tier={tier}>
            <ModelSelect
              label={labelOf(key, tier)}
              blank="Chat's own"
              value={text(settings[key])}
              models={models}
              disabled={disabled}
              offProviders={disabledProviders}
              onChange={(v) => void setSetting(key, v)}
            />
          </div>
        </SelectRow>
      ))}
      {state.status === "ready" && (
        <ModelsTable
          models={state.models}
          disabled={disabled}
          providers={providers}
          disabledProviders={disabledProviders}
          providerError={providerError}
          onChange={(next) => void setSetting(OPENCODE_KEYS.disabledModels, next)}
          onProvider={(id, on) => void switchProvider(id, on)}
        />
      )}
      <SavedRules />
    </div>
  );
}
