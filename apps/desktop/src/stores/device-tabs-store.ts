import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { isSharingOpenTabs } from "@/lib/device-tabs";
import * as tauri from "@/lib/tauri";
import type { DeviceTabsOfDevice } from "@/lib/tauri";

/** Rust's notice that another device's list changed in this window's vault (a sync brought it). */
export const DEVICE_TABS_CHANGED_EVENT = "device-tabs:changed";

interface DeviceTabsState {
  /** The other devices with something open, newest first. */
  devices: DeviceTabsOfDevice[];
  refresh: () => Promise<void>;
}

let latest = 0;

export const useDeviceTabsStore = create<DeviceTabsState>((set) => ({
  devices: [],
  // The newest request wins: a slow answer never replaces a newer one.
  refresh: async () => {
    const mine = ++latest;
    if (!isSharingOpenTabs()) {
      set({ devices: [] });
      return;
    }
    try {
      const listing = await tauri.deviceTabsList();
      if (mine === latest) set({ devices: listing.devices.filter((d) => d.tabs.length > 0) });
    } catch {
      if (mine === latest) set({ devices: [] });
    }
  },
}));

/** Refreshes the list whenever Rust reports a change; returns the stop. */
export function followDeviceTabs(): () => void {
  const unlisten = listen(DEVICE_TABS_CHANGED_EVENT, () => {
    void useDeviceTabsStore.getState().refresh();
  });
  return () => void unlisten.then((fn) => fn());
}
