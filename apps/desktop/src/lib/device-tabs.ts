// Open tabs per device (SPECs/device-tabs-spec.md): this device's tabs are written into the vault
// (`.writer/sessions/<device-id>.json`) while `workspace.sync-open-tabs` is on; the other devices'
// are read back and opened here through the one link-activation path. Rust owns the file, the
// validation and the gate (nothing is read or written while the setting is off); this module only
// maps the session snapshot to the tab list and the list to a link target.
import timing from "@shared/device-tabs.json";
import { deserializeLocation, pageKind } from "@/components/editor-area/page-kinds";
import type { LinkTarget } from "@/lib/link-activation";
import { relativeInVault } from "@/lib/paths";
import * as tauri from "@/lib/tauri";
import type { DeviceTab, SessionTabData } from "@/lib/tauri";
import { useSettingsStore } from "@/stores/settings-store";

export const SYNC_OPEN_TABS_SETTING = "workspace.sync-open-tabs";
export const DEVICE_NAME_SETTING = "workspace.device-name";
/** An open window ticks this often; Rust decides whether a write is due. The one value is
 *  `shared/device-tabs.json`, which Rust reads too: a device not seen for an hour drops off the
 *  other devices' lists. */
export const HEARTBEAT_MS = timing.heartbeatSecs * 1000;

/** On by default: only an explicit `false` turns it off (the settings may not have loaded yet). */
export function isSharingOpenTabs(settings = useSettingsStore.getState().settings): boolean {
  return settings[SYNC_OPEN_TABS_SETTING] !== false;
}

export function deviceNameSetting(settings = useSettingsStore.getState().settings): string {
  const name = settings[DEVICE_NAME_SETTING];
  return typeof name === "string" ? name : "";
}

/** The session's tabs that name a file inside the vault (a graph, settings or a file elsewhere has
 *  nothing to open on another device), with where the active one moved to. */
export function deviceTabsFromSession(
  root: string,
  tabs: SessionTabData[],
  activeIndex: number | null,
): { tabs: DeviceTab[]; active: number | null } {
  const out: DeviceTab[] = [];
  let active: number | null = null;
  tabs.forEach((tab, i) => {
    const location = deserializeLocation(tab.location);
    if (!location) return;
    const kind = pageKind(location);
    const abs = kind.primaryPath(location);
    const path = abs ? relativeInVault(abs, root) : null;
    if (!path) return;
    if (i === activeIndex) active = out.length;
    out.push({ path, title: kind.title(location), ...(tab.pinned ? { pinned: true } : {}) });
  });
  return { tabs: out, active };
}

/** Writes this device's tabs while sharing is on; best-effort like the session itself. Rust skips
 *  a write that would change nothing. */
export async function shareDeviceTabs(
  root: string,
  tabs: SessionTabData[],
  activeIndex: number | null,
): Promise<void> {
  if (!isSharingOpenTabs()) return;
  const shared = deviceTabsFromSession(root, tabs, activeIndex);
  try {
    await tauri.deviceTabsPublish(root, shared.tabs, shared.active);
  } catch {
    // best-effort
  }
}

/** The file of a listed tab as a link: it opens like any link (middle click, Cmd/Ctrl+click). */
export function deviceTabTarget(root: string, path: string): LinkTarget {
  return { kind: "file", path: `${root.replace(/[\\/]$/, "")}/${path}` };
}

interface SyncDeps {
  /** The window's vault root, null with none open. */
  root: () => string | null;
  /** The editor's tabs now. */
  snapshot: () => { tabs: SessionTabData[]; activeIndex: number | null };
}

/** Keeps the shared list true to the settings, from one listener: turning sharing on publishes
 *  the tabs open now, turning it off deletes this device's own file, a new device name is
 *  published, and an open window refreshes its list every [`HEARTBEAT_MS`]. Returns the stop. */
let stopInstalled: (() => void) | null = null;

export function installDeviceTabsSync(deps: SyncDeps): () => void {
  // one listener per window: installing again replaces the last
  stopInstalled?.();
  let sharing = isSharingOpenTabs();
  let name = deviceNameSetting();
  const publishNow = () => {
    const root = deps.root();
    if (!root) return;
    const { tabs, activeIndex } = deps.snapshot();
    void shareDeviceTabs(root, tabs, activeIndex);
  };
  const stopSettings = useSettingsStore.subscribe((state) => {
    const nowSharing = isSharingOpenTabs(state.settings);
    const nowName = deviceNameSetting(state.settings);
    const wasSharing = sharing;
    const wasName = name;
    sharing = nowSharing;
    name = nowName;
    if (nowSharing && !wasSharing) return publishNow();
    if (!nowSharing && wasSharing) {
      const root = deps.root();
      if (root) void tauri.deviceTabsRemoveOwn(root).catch(() => {});
      return;
    }
    if (nowSharing && nowName !== wasName) publishNow();
  });
  const timer = setInterval(() => {
    if (isSharingOpenTabs()) publishNow();
  }, HEARTBEAT_MS);
  const stop = () => {
    stopSettings();
    clearInterval(timer);
    if (stopInstalled === stop) stopInstalled = null;
  };
  stopInstalled = stop;
  return stop;
}
