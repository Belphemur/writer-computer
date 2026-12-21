import { useMemo } from "react";
import { useAllSettings, useSetSetting } from "@/hooks/use-settings";
import { AGENT_TIERS, claudeTierSettingKey } from "@features/agent/web/lib/agent-roles";
import { DEFAULT_MODEL_ID, isValidModelId } from "@features/agent/web/lib/model-ids";
import { isModelOn, type BackendModel } from "@/lib/features/agent-backends";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { Dropdown, type DropdownFreeEntry } from "@/components/dropdown/dropdown";
import { SelectRow } from "@/components/settings-panel/select-row";

const PINNED = [{ value: DEFAULT_MODEL_ID, label: "Chat's own model" }];
/** A name that is not in the list (an alias or a full name), validated like `agent.model`. */
const CUSTOM: DropdownFreeEntry = {
  validate: isValidModelId,
  always: true,
  invalidHint: "Use letters, digits and . _ : [ ] / - only, not starting with a dash.",
};

/** One tier's model: a dropdown of the backend's model list, with a way to type any other alias or full
 *  name. Blank or an unusable stored value is the tier's default (the schema default); Rust
 *  resolves it, this only shows it. */
function TierModelRow({
  tier,
  options,
}: {
  tier: string;
  options: readonly { value: string; label: string }[];
}) {
  const key = claudeTierSettingKey(tier);
  const def = SETTINGS_SCHEMA.find((d) => d.key === key);
  const stored = useAllSettings()[key];
  const setSetting = useSetSetting();
  const fallback = typeof def?.default === "string" ? def.default : DEFAULT_MODEL_ID;
  const value = (typeof stored === "string" ? stored.trim() : "") || fallback;

  return (
    <SelectRow title={def?.label ?? tier} description={def?.description ?? ""}>
      <div data-agent-tier-model={tier} className="flex shrink-0 flex-col items-end gap-1.5">
        <Dropdown
          ariaLabel={def?.label ?? tier}
          value={value}
          pinned={PINNED}
          options={options}
          freeEntry={CUSTOM}
          onChange={(id) => void setSetting(key, id)}
        />
      </div>
    </SelectRow>
  );
}

/** The sub-agent model settings of the Claude backend, one row per tier of the roles registry,
 *  each a dropdown of the models that are on (`models` is the live list and the custom names). */
export function TierModels({
  models,
  disabled,
}: {
  models: readonly BackendModel[];
  disabled: readonly string[];
}) {
  const options = useMemo(
    () =>
      models
        .filter((m) => m.id !== DEFAULT_MODEL_ID && isModelOn(m, disabled, []))
        .map((m) => ({ value: m.id, label: m.label })),
    [models, disabled],
  );
  return (
    <div
      data-agent-tier-models
      className="overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)] [&>*:first-child]:border-t-0"
    >
      {AGENT_TIERS.map((tier) => (
        <TierModelRow key={tier} tier={tier} options={options} />
      ))}
    </div>
  );
}
