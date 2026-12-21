import { useAllSettings, useResetSetting, useSetSetting } from "@/hooks/use-settings";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { isVisible, scopeOf, type SettingDef } from "@/lib/settings-schema";
import { SettingControl } from "./setting-control";

/** The scope argument of a row's write: only a vault row names one, the rest keep the default. */
const scopeArgs = (def: SettingDef): ["workspace"] | [] =>
  scopeOf(def) === "workspace" ? ["workspace"] : [];

/** What the user did to a row: wrote `value`, or reset it. */
export interface SettingAction {
  value?: unknown;
  reset: boolean;
}

/** The one renderer of a list of schema entries: a card with a `SettingControl` per entry. Used by
 *  the category blocks, the Agent section's generic rows and the Features section. `around`, when
 *  given, decides what a change does: it gets the write (`run`) and may ask first, or do more
 *  after it, so a setting with a side step needs no row of its own. */
export function SettingRows({
  defs,
  around,
}: {
  defs: readonly SettingDef[];
  around?: (
    def: SettingDef,
    action: SettingAction,
    run: () => Promise<void> | void,
  ) => Promise<void> | void;
}) {
  const settings = useAllSettings();
  const setSetting = useSetSetting();
  const resetSetting = useResetSetting();
  const vault = useWorkspaceRoot();
  // a row that writes the vault's own config has nowhere to write until a vault is open
  const shown = defs.filter(
    (def) => isVisible(def, settings) && (scopeOf(def) !== "workspace" || vault),
  );
  return (
    <div className="overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]">
      {shown.map((def, i) => (
        <div
          key={def.key}
          className={i === 0 ? undefined : "border-t border-[var(--line-subtler)]"}
        >
          <SettingControl
            def={def}
            value={settings[def.key]}
            onChange={(value) => {
              const run = () => setSetting(def.key, value, ...scopeArgs(def));
              return around ? around(def, { value, reset: false }, run) : run();
            }}
            onReset={() => {
              const run = () => resetSetting(def.key, ...scopeArgs(def));
              void (around ? around(def, { reset: true }, run) : run());
            }}
            isModified={JSON.stringify(settings[def.key]) !== JSON.stringify(def.default)}
          />
        </div>
      ))}
    </div>
  );
}
