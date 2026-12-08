import { FOOTER_ITEMS, type FooterItemSettingKey } from "./footer-items";
import { showNativeContextMenu, type MenuItemSpec, type MenuPoint } from "./editor-context-menu";

export interface FooterContextMenuState {
  /** Current visibility per item setting key. */
  visibility: Record<FooterItemSettingKey, boolean>;
  /** Called with the setting key and the new visibility value. */
  onToggle: (key: FooterItemSettingKey, visible: boolean) => void;
}

/**
 * Build the check-item entries for the footer context menu. Every item is
 * always listed (checked = currently visible) so a hidden item can be
 * re-shown from the same menu. Pulled out from `showFooterContextMenu` so it
 * can be unit-tested without the Tauri runtime.
 */
type FooterMenuEntry = Extract<MenuItemSpec, { kind: "check" }>;

export function buildFooterMenuItemsSpec(state: FooterContextMenuState): FooterMenuEntry[] {
  return FOOTER_ITEMS.map(({ settingKey, menuLabel }) => ({
    kind: "check" as const,
    id: settingKey,
    text: menuLabel,
    checked: state.visibility[settingKey],
    action: () => state.onToggle(settingKey, !state.visibility[settingKey]),
  }));
}

/**
 * Build a Tauri native menu of check items and pop it up at `at` (the right-click's point).
 * The menu dismisses through the OS, not via JS.
 */
export async function showFooterContextMenu(
  state: FooterContextMenuState,
  at?: MenuPoint,
): Promise<void> {
  await showNativeContextMenu(buildFooterMenuItemsSpec(state), at);
}
