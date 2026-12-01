import { useEffect } from "react";
import { deviceNameSetting, deviceTabTarget, isSharingOpenTabs } from "@/lib/device-tabs";
import { linkHandlers } from "@/lib/link-activation";
import { getFileName } from "@/lib/paths";
import { formatRelativeTime } from "@/lib/relative-time";
import type { DeviceTabRow } from "@/lib/tauri";
import { followDeviceTabs, useDeviceTabsStore } from "@/stores/device-tabs-store";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

function TabButton({ root, tab }: { root: string; tab: DeviceTabRow }) {
  const handlers = linkHandlers(deviceTabTarget(root, tab.path));
  // A tab whose file is gone here stays listed, greyed out and inert.
  return (
    <button
      type="button"
      disabled={!tab.exists}
      aria-description={tab.exists ? undefined : "Not in this vault"}
      title={tab.exists ? tab.path : `${tab.path} (not in this vault)`}
      className="block w-full truncate rounded px-2 py-1 text-left text-[13px] text-[var(--text-secondary)] transition-colors enabled:hover:bg-[var(--bg-hover)] enabled:hover:text-[var(--text-primary)] disabled:opacity-40"
      {...(tab.exists ? handlers : {})}
    >
      {tab.title || getFileName(tab.path)}
    </button>
  );
}

/** "Tabs from other devices", grouped by device like the new-tab page of a browser. Renders
 *  nothing while sharing is off or no other device has a tab open. */
export function DeviceTabsList() {
  const root = useWorkspaceStore((s) => s.root);
  const devices = useDeviceTabsStore((s) => s.devices);
  const refresh = useDeviceTabsStore((s) => s.refresh);
  // The setting and the device name apply at once: a switch refetches (off clears the list).
  const sharing = useSettingsStore((s) => isSharingOpenTabs(s.settings));
  const name = useSettingsStore((s) => deviceNameSetting(s.settings));

  useEffect(() => {
    void refresh();
  }, [refresh, root, sharing, name]);
  // Another device's file changed (Rust watches the folder): only while the list can show.
  useEffect(() => (sharing ? followDeviceTabs() : undefined), [sharing]);

  if (!root || !sharing || devices.length === 0) return null;
  return (
    <section aria-label="Tabs from other devices" className="mt-8 w-full max-w-[360px]">
      <h2 className="mb-2 text-[11px] uppercase tracking-[0.12em] text-[var(--text-icon-muted)]">
        Tabs from other devices
      </h2>
      {devices.map((device) => (
        <div key={device.device_id} className="mb-3">
          <div className="flex items-baseline justify-between gap-3 px-2 text-[12px] text-[var(--text-primary)]">
            <span className="truncate">{device.device_name}</span>
            <span className="shrink-0 text-[11px] text-[var(--text-icon-muted)]">
              {formatRelativeTime(device.updated_at)}
            </span>
          </div>
          {device.tabs.map((tab, i) => (
            <TabButton key={`${tab.path}:${i}`} root={root} tab={tab} />
          ))}
        </div>
      ))}
    </section>
  );
}
