// Settings > Heading colors: one row per level (H1–H6). The control is the settings engine's
// `ColorControl` ("like we already have"), and the schema's "auto" default — the accent ramp in
// `../heading-colors.css` — is what a row shows and what "Auto" resets to. Terse: labels, one
// hint, no prose.
import { useMemo } from "react";
import { ColorControl, ResetPill } from "@/components/settings-panel/setting-control";
import { useAllSettings, useResetSetting, useSetSetting } from "@/hooks/use-settings";
import { FEATURE_SETTINGS, type SettingDef } from "@/lib/settings-schema";

const LEVELS = [1, 2, 3, 4, 5, 6] as const;

const MUTED = "text-[var(--text-muted)]";

/** The ramp color of a level as a hex, for the swatch preview (best-effort: "" where the
 *  webview or the test DOM cannot resolve `color-mix` through a canvas). */
function derivedHex(level: number): string {
  try {
    const probe = document.createElement("span");
    probe.style.color = `var(--heading-color-${level})`;
    document.body.appendChild(probe);
    const resolved = getComputedStyle(probe).color;
    probe.remove();
    const context = document.createElement("canvas").getContext("2d");
    if (!resolved || !context) return "";
    context.fillStyle = resolved;
    return /^#[0-9a-f]{6}$/i.test(context.fillStyle) ? context.fillStyle.toUpperCase() : "";
  } catch {
    return "";
  }
}

const ROW = "flex items-center justify-between gap-4 px-4 py-3";

/** One level: its label, an "Auto" reset when overridden, and the color control — showing the
 *  derived color while the level follows the ramp, so the picker always opens from where it is. */
function HeadingRow({
  def,
  value,
  preview,
  onChange,
  onReset,
}: {
  def: SettingDef;
  value: unknown;
  preview: string;
  onChange: (value: string) => void;
  onReset: () => void;
}) {
  // The schema's default is the "auto" sentinel; an absent key is auto too.
  const isAuto = value === undefined || JSON.stringify(value) === JSON.stringify(def.default);
  // The control is keyed on the value it shows (the engine's re-key contract, `setting-control.tsx`),
  // so an external change — including a re-derived preview — remounts it and resets its text.
  const controlValue = isAuto ? preview : (value as string);
  return (
    <div className={ROW}>
      <div className="text-[13px] font-medium text-[var(--text-primary)]">{def.label}</div>
      <div className="flex shrink-0 items-center gap-2">
        <ResetPill
          label="Auto"
          title="Reset to derived color"
          onReset={onReset}
          visible={!isAuto}
        />
        <ColorControl key={controlValue} value={controlValue} onChange={onChange} />
      </div>
    </div>
  );
}

export function HeadingColorsSection() {
  const defs = (FEATURE_SETTINGS["heading-colors"] ?? []) as readonly SettingDef[];
  const settings = useAllSettings();
  const setSetting = useSetSetting();
  const resetSetting = useResetSetting();
  // Previews follow the settings record: an accent, preset or settings-write mode change
  // re-derives them. An OS light/dark flip on `appearance.theme: system` re-applies the theme
  // with no settings write, so the previews keep the previous mode's colors until the next
  // write; the real headings are correct — the ramp is pure CSS and re-derives live.
  const previews = useMemo(() => LEVELS.map(derivedHex), [settings]);

  return (
    <div className="space-y-6">
      <p className={`px-1 text-[12px] ${MUTED}`}>
        Headings use the accent, fading toward the text color.
      </p>
      <div className="overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]">
        {defs.map((def, i) => (
          <div
            key={def.key}
            className={i === 0 ? undefined : "border-t border-[var(--line-subtler)]"}
          >
            <HeadingRow
              def={def}
              value={settings[def.key]}
              preview={previews[i] ?? ""}
              onChange={(v) => void setSetting(def.key, v)}
              onReset={() => void resetSetting(def.key)}
            />
          </div>
        ))}
      </div>
    </div>
  );
}
