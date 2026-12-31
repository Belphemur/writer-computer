import { useEffect } from "react";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { createSettingsTab, useEditorStore } from "@/stores/editor-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { getWorkspaceChromeMode } from "@/lib/compact-mode";
import { CLOSE_REQUESTED_EVENT } from "@/lib/close-window";
import {
  SECRET_ENTRY_DONE,
  SECRET_ENTRY_FAILED,
  secretEntryFailedText,
  type SecretEntryFailed,
} from "@/lib/secrets-client";
import { useSecretsStore } from "@/stores/secrets-store";
import { saveAndDestroyWindow } from "@/stores/window-close";

// Native menu items that drive in-app navigation emit a Tauri event from the
// Rust menu handler. Add the (event-name → handler) pair here to subscribe;
// the hook below registers each entry once for the window's lifetime.
//
// Handlers must read store state at call time (`useStore.getState()`) rather
// than closing over hook callbacks, so the listener registration can stay
// stable across renders.
export const MENU_EVENT_HANDLERS: Record<string, (payload?: unknown) => void> = {
  "menu:open-preferences": openPreferences,
  // Every close of this window off macOS: Rust prevents the close and asks for this.
  [CLOSE_REQUESTED_EVENT]: () => void saveAndDestroyWindow(),
  // The secret-entry window this one opened stored something: running plugins read what they may see
  // again, whether or not Settings is still open.
  [SECRET_ENTRY_DONE]: () => void useSecretsStore.getState().entered(),
  // The secret-entry window this one opened was cancelled while it worked, and the work failed.
  [SECRET_ENTRY_FAILED]: (payload) =>
    showEditorNotice(secretEntryFailedText(payload as SecretEntryFailed), { sticky: true }),
};

/** Opens (or focuses) the Settings tab: the macOS menu item and Linux's Ctrl+, both come here. */
export function openPreferences() {
  const { root, chromeMode } = useWorkspaceStore.getState();
  if (getWorkspaceChromeMode(root, chromeMode) === "compact-file") return;

  useEditorStore
    .getState()
    .openOrFocus((tab) => tab.location.kind === "settings", createSettingsTab);
}

export function useMenuEvents() {
  useEffect(() => {
    // This window's own listener, never the global `listen` (its target is `Any`: every window
    // would hear an event meant for one, and closing one window closed them all).
    const here = getCurrentWebviewWindow();
    const unlistens = Object.entries(MENU_EVENT_HANDLERS).map(([event, handler]) =>
      here.listen(event, (e) => handler(e.payload)),
    );
    return () => {
      for (const p of unlistens) {
        void p.then((fn) => fn());
      }
    };
  }, []);
}
