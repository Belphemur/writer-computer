// The heading colors applied: the `data-heading-colors` attribute turns the CSS ramp on
// (`heading-colors.css`) and the six per-level settings go inline on `:root` (an inline var
// beats the attribute rules). "auto" — the schema default, or an absent key — removes the
// inline var so the ramp shows; a hex sets it. Every write runs through the activation's
// `ctx`, so deactivation (the kill switch, a crash) removes the attribute and all six vars:
// off degrades to the plain foreground with nothing left behind.
import type { FeatureContext } from "@/lib/features/types";
import { useSettingsStore } from "@/stores/settings-store";
import "./heading-colors.css";

/** The attribute the ramp is keyed to. */
export const ATTRIBUTE = "data-heading-colors";

const LEVELS = [1, 2, 3, 4, 5, 6] as const;

/** The sentinel `heading-colors.<level>` holds when the level follows the ramp. */
export const AUTO = "auto";

/** "auto" (or an absent/blank value) means the CSS ramp; anything else is a hex override. */
function overrideOf(value: unknown): string | null {
  return typeof value === "string" && value !== AUTO && value !== "" ? value : null;
}

export function apply(ctx: FeatureContext): void {
  const root = document.documentElement;
  // Registered first: a failure later in this body (or in the import above it) is contained by
  // the host and still leaves no attribute and no inline vars.
  ctx.onDispose(() => {
    root.removeAttribute(ATTRIBUTE);
    for (const level of LEVELS) root.style.removeProperty(`--heading-color-${level}`);
  });

  const sync = (settings: Record<string, unknown>) => {
    for (const level of LEVELS) {
      const color = overrideOf(settings[`heading-colors.h${level}`]);
      if (color === null) root.style.removeProperty(`--heading-color-${level}`);
      else root.style.setProperty(`--heading-color-${level}`, color);
    }
  };

  root.setAttribute(ATTRIBUTE, "");
  sync(useSettingsStore.getState().settings);
  ctx.subscribe(useSettingsStore, (state) => sync(state.settings));
}
