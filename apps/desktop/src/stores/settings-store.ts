import { create } from "zustand";
import * as tauri from "@/lib/tauri";
import { applyCssVarBindings, applyTheme } from "@/lib/theme";
import type { SettingsMap, SettingKey } from "@/lib/settings-schema";

interface SettingsState {
  /** Flat record from key → value. Stored as `Record<string, unknown>` since
   *  IPC returns untyped JSON; per-key reads should go through the typed
   *  `useSetting<K>` hook (or `getSetting<K>`) which narrows via SettingsMap. */
  settings: Record<string, unknown>;
  isLoaded: boolean;

  loadSettings: () => Promise<void>;
  getSetting: <K extends SettingKey>(key: K) => SettingsMap[K] | undefined;
  setSetting: (key: string, value: unknown, scope?: "global" | "workspace") => Promise<void>;
  /** A draft: sets the value in memory and runs the side effects (the cssVar binding), queues no
   *  disk write. A later `setSetting` for the key commits it; a draft that is never committed is
   *  replaced by the next write's persisted value or by a reload. Not a write path: for a control
   *  that changes a value many times a second (a pinch, a slider while it is dragged). */
  previewSetting: (key: string, value: unknown) => void;
  /** Whether a draft of `key` waits for its commit. */
  hasDraft: (key: string) => boolean;
  /** Commit the draft of `key`: one `setSetting` of the value shown now. Writes nothing when there
   *  is no draft (another write or reset of the key, or a reload, dropped it) or the draft ended
   *  where it started. */
  commitDraft: (key: string) => Promise<void>;
  resetSetting: (key: string, scope?: "global" | "workspace") => Promise<void>;
  /** Single entry point for hydrating settings from the backend. Sets
   *  `isLoaded`, replaces the store, and runs side effects (theme tokens,
   *  data-theme attribute, css-var bindings). Call from startup and from
   *  any future "reload from backend" path — never push settings via setState
   *  elsewhere. The schema is not stored: it's a static import from
   *  `@/lib/settings-schema`. */
  hydrateFromBackend: (payload: { settings: Record<string, unknown> }) => void;
}

function applySettingsSideEffects(settings: Record<string, unknown>) {
  applyTheme(settings["appearance.theme"], settings);
  applyCssVarBindings(settings);
}

interface PersistedSettingValue {
  exists: boolean;
  value: unknown;
}

interface SettingWriteQueue {
  tail: Promise<unknown>;
  latestVersion: number;
  lastPersisted: PersistedSettingValue;
}

// One ordered persistence lane per key. Settings remain optimistic in Zustand
// and CSS, but an older IPC write can never finish after a newer write.
const settingWriteQueues = new Map<string, SettingWriteQueue>();

// A draft (`previewSetting`) per key: `start` is the value shown when it began (a draft that ends
// there writes nothing); `base` is the value on disk (null while a write is still in flight, set
// when it settles), which the write queue a later commit creates takes as `lastPersisted`, so a
// failed write rolls back to the disk's value, never to the draft. Any write or reset of the key
// and any reload drops the draft: it is replaced, so it is never committed after that.
interface Draft {
  start: PersistedSettingValue;
  base: PersistedSettingValue | null;
}
const drafts = new Map<string, Draft>();

function takeDraft(key: string): Draft | undefined {
  const draft = drafts.get(key);
  drafts.delete(key);
  return draft;
}

/** A write settled: the draft that began during it now knows what is on disk. */
function adoptDraftBase(key: string, persisted: PersistedSettingValue) {
  const draft = drafts.get(key);
  if (draft && draft.base === null) draft.base = persisted;
}

function getWriteQueue(
  key: string,
  settings: Record<string, unknown>,
  base?: PersistedSettingValue | null,
): SettingWriteQueue {
  const existing = settingWriteQueues.get(key);
  if (existing) return existing;
  const queue: SettingWriteQueue = {
    tail: Promise.resolve(),
    latestVersion: 0,
    lastPersisted: base ?? {
      exists: Object.prototype.hasOwnProperty.call(settings, key),
      value: settings[key],
    },
  };
  settingWriteQueues.set(key, queue);
  return queue;
}

function persistedValueFor(key: string, settings: Record<string, unknown>): PersistedSettingValue {
  return {
    exists: Object.prototype.hasOwnProperty.call(settings, key),
    value: settings[key],
  };
}

function replaceSettingValue(
  settings: Record<string, unknown>,
  key: string,
  persisted: PersistedSettingValue,
): Record<string, unknown> {
  const nextSettings = { ...settings };
  if (persisted.exists) nextSettings[key] = persisted.value;
  else delete nextSettings[key];
  return nextSettings;
}

function settingValueMatches(
  settings: Record<string, unknown>,
  key: string,
  persisted: PersistedSettingValue,
): boolean {
  return (
    Object.prototype.hasOwnProperty.call(settings, key) === persisted.exists &&
    (!persisted.exists || settingValuesEqual(settings[key], persisted.value))
  );
}

function settingValuesEqual(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (!Array.isArray(left) || !Array.isArray(right) || left.length !== right.length) return false;
  return left.every((value, index) => Object.is(value, right[index]));
}

export const useSettingsStore = create<SettingsState>((set, get) => ({
  settings: {},
  isLoaded: false,

  loadSettings: async () => {
    const settings = await tauri.getSettings();
    drafts.clear();
    set({ settings, isLoaded: true });
    applySettingsSideEffects(settings);
  },

  getSetting: <K extends SettingKey>(key: K): SettingsMap[K] | undefined => {
    return get().settings[key as string] as SettingsMap[K] | undefined;
  },

  setSetting: async (key: string, value: unknown, scope: "global" | "workspace" = "global") => {
    const queue = getWriteQueue(key, get().settings, takeDraft(key)?.base);
    const version = ++queue.latestVersion;

    let didOptimisticallyChange = false;
    set((state) => {
      if (
        Object.prototype.hasOwnProperty.call(state.settings, key) &&
        settingValuesEqual(state.settings[key], value)
      ) {
        return state;
      }
      didOptimisticallyChange = true;
      return { settings: { ...state.settings, [key]: value } };
    });
    if (didOptimisticallyChange) applySettingsSideEffects(get().settings);

    const write = queue.tail
      .catch(() => {
        // A later queued value still gets a chance to persist after an earlier
        // failure; rollback is decided by mutation version below.
      })
      .then(() => tauri.setSetting(key, value, scope));
    queue.tail = write;

    try {
      const persistedValue = await write;
      queue.lastPersisted = { exists: true, value: persistedValue };
      adoptDraftBase(key, queue.lastPersisted);
      if (queue.latestVersion === version) {
        let didReconcile = false;
        set((state) => {
          const persisted = { exists: true, value: persistedValue };
          if (settingValueMatches(state.settings, key, persisted)) return state;
          didReconcile = true;
          return { settings: replaceSettingValue(state.settings, key, persisted) };
        });
        if (didReconcile) applySettingsSideEffects(get().settings);
      }
    } catch (error) {
      adoptDraftBase(key, queue.lastPersisted);
      if (queue.latestVersion === version) {
        let didRollBack = false;
        set((state) => {
          if (settingValueMatches(state.settings, key, queue.lastPersisted)) return state;
          didRollBack = true;
          return { settings: replaceSettingValue(state.settings, key, queue.lastPersisted) };
        });
        if (didRollBack) applySettingsSideEffects(get().settings);
      }
      throw error;
    } finally {
      if (queue.tail === write) settingWriteQueues.delete(key);
    }
  },

  previewSetting: (key: string, value: unknown) => {
    const current = get().settings;
    if (
      Object.prototype.hasOwnProperty.call(current, key) &&
      settingValuesEqual(current[key], value)
    )
      return;
    const queue = settingWriteQueues.get(key);
    if (!drafts.has(key)) {
      const shown = persistedValueFor(key, current);
      drafts.set(key, { start: shown, base: queue ? null : shown });
    }
    // The draft supersedes a write in flight: its settle must not reconcile the old value over it.
    if (queue) queue.latestVersion++;
    set({ settings: { ...current, [key]: value } });
    applySettingsSideEffects(get().settings);
  },

  hasDraft: (key: string) => drafts.has(key),

  commitDraft: (key: string) => {
    const draft = drafts.get(key);
    if (!draft) return Promise.resolve();
    const current = get().settings;
    // What the draft must end at to need no write: the disk's value once known (a write in flight
    // when it began has settled, or failed), else the value shown when it began.
    if (settingValueMatches(current, key, draft.base ?? draft.start)) {
      drafts.delete(key);
      return Promise.resolve();
    }
    return get().setSetting(key, current[key]);
  },

  resetSetting: async (key: string, scope: "global" | "workspace" = "global") => {
    const queue = getWriteQueue(key, get().settings, takeDraft(key)?.base);
    const version = ++queue.latestVersion;
    let resetValue = queue.lastPersisted;

    const write = queue.tail
      .catch(() => {
        // Reset still runs after a failed earlier mutation in this key's lane.
      })
      .then(async () => {
        await tauri.resetSetting(key, scope);
        resetValue = persistedValueFor(key, await tauri.getSettings());
      });
    queue.tail = write;

    try {
      await write;
      queue.lastPersisted = resetValue;
      if (queue.latestVersion === version) {
        let didReset = false;
        set((state) => {
          if (settingValueMatches(state.settings, key, resetValue)) return state;
          didReset = true;
          return { settings: replaceSettingValue(state.settings, key, resetValue) };
        });
        if (didReset) applySettingsSideEffects(get().settings);
      }
    } catch (error) {
      if (queue.latestVersion === version) {
        let didRollBack = false;
        set((state) => {
          if (settingValueMatches(state.settings, key, queue.lastPersisted)) return state;
          didRollBack = true;
          return { settings: replaceSettingValue(state.settings, key, queue.lastPersisted) };
        });
        if (didRollBack) applySettingsSideEffects(get().settings);
      }
      throw error;
    } finally {
      if (queue.tail === write) settingWriteQueues.delete(key);
    }
  },

  hydrateFromBackend: ({ settings }) => {
    drafts.clear();
    set({ settings, isLoaded: true });
    applySettingsSideEffects(settings);
  },
}));

// Settings are hydrated by resolveStartup() via get_startup_state before the first render.
// loadSettings() remains available for runtime reloads (e.g. settings page).
