import { beforeEach, describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/lib/theme", () => ({ applyTheme: vi.fn(), applyCssVarBindings: vi.fn() }));

import { invoke } from "@tauri-apps/api/core";
import { applyCssVarBindings } from "../src/lib/theme";
import { useSettingsStore } from "../src/stores/settings-store";

const mockedInvoke = vi.mocked(invoke);
const KEY = "editor.zoom";
const writes = () => mockedInvoke.mock.calls.filter(([command]) => command === "set_setting");

describe("previewSetting", () => {
  beforeEach(() => {
    useSettingsStore.getState().hydrateFromBackend({ settings: { [KEY]: 100 } }); // drops drafts
    vi.clearAllMocks();
    mockedInvoke.mockImplementation((command, args) =>
      Promise.resolve(
        command === "get_settings"
          ? {}
          : ((args as { value?: unknown } | undefined)?.value ?? null),
      ),
    );
  });

  test("sets the value, runs the css bindings and writes nothing", async () => {
    useSettingsStore.getState().previewSetting(KEY, 130);
    await Promise.resolve();
    const settings = useSettingsStore.getState().settings;
    expect(settings[KEY]).toBe(130);
    expect(applyCssVarBindings).toHaveBeenLastCalledWith(settings);
    expect(writes()).toHaveLength(0);
  });

  test("an equal value changes nothing", () => {
    useSettingsStore.getState().previewSetting(KEY, 100);
    expect(applyCssVarBindings).not.toHaveBeenCalled();
  });

  test("a commit with setSetting writes once", async () => {
    const { previewSetting, setSetting } = useSettingsStore.getState();
    previewSetting(KEY, 120);
    previewSetting(KEY, 130);
    await setSetting(KEY, 130);
    expect(writes()).toEqual([["set_setting", { key: KEY, value: 130, scope: "global" }]]);
    expect(useSettingsStore.getState().settings[KEY]).toBe(130);
  });

  test("an uncommitted preview is replaced by the next write of the key", async () => {
    const { previewSetting, setSetting } = useSettingsStore.getState();
    previewSetting(KEY, 170);
    await setSetting(KEY, 110);
    expect(useSettingsStore.getState().settings[KEY]).toBe(110);
    expect(useSettingsStore.getState().hasDraft(KEY)).toBe(false);
  });

  test("a preview made while a write is in flight is not reconciled away when it settles", async () => {
    let release!: (value: unknown) => void;
    mockedInvoke.mockImplementationOnce(() => new Promise((resolve) => (release = resolve)));
    const { previewSetting, commitDraft, setSetting } = useSettingsStore.getState();
    const inFlight = setSetting(KEY, 110);
    await Promise.resolve(); // the write reaches the IPC
    await Promise.resolve();
    previewSetting(KEY, 130);
    release(110);
    await inFlight;
    expect(useSettingsStore.getState().settings[KEY]).toBe(130);
    // ...and the final value is committed.
    await commitDraft(KEY);
    expect(writes().map(([, args]) => (args as { value: unknown }).value)).toEqual([110, 130]);
  });

  test("commitDraft writes nothing after another write or a reset of the key", async () => {
    const { previewSetting, commitDraft, setSetting, resetSetting } = useSettingsStore.getState();
    previewSetting(KEY, 150);
    await setSetting(KEY, 120); // Preferences
    mockedInvoke.mockClear();
    await commitDraft(KEY);
    expect(writes()).toHaveLength(0);

    previewSetting(KEY, 150);
    await resetSetting(KEY);
    mockedInvoke.mockClear();
    await commitDraft(KEY);
    expect(writes()).toHaveLength(0);
  });

  test("a draft that ends where it began writes nothing", async () => {
    const { previewSetting, commitDraft } = useSettingsStore.getState();
    previewSetting(KEY, 150);
    previewSetting(KEY, 100);
    await commitDraft(KEY);
    expect(writes()).toHaveLength(0);
  });

  test("a failed commit rolls back to the persisted value, not to the draft", async () => {
    mockedInvoke.mockImplementation(() => Promise.reject(new Error("disk")));
    const { previewSetting, setSetting } = useSettingsStore.getState();
    previewSetting(KEY, 200);
    vi.mocked(applyCssVarBindings).mockClear();
    await expect(setSetting(KEY, 200)).rejects.toThrow("disk");
    const settings = useSettingsStore.getState().settings;
    expect(settings[KEY]).toBe(100);
    expect(applyCssVarBindings).toHaveBeenLastCalledWith(settings);
  });

  test("A: a draft back at the start of a failed in-flight write still writes it", async () => {
    let fail!: (error: Error) => void;
    mockedInvoke.mockImplementationOnce(() => new Promise((_, reject) => (fail = reject)));
    const { previewSetting, commitDraft, setSetting } = useSettingsStore.getState();
    const inFlight = setSetting(KEY, 110).catch(() => {});
    await Promise.resolve();
    await Promise.resolve();
    previewSetting(KEY, 130);
    previewSetting(KEY, 110);
    fail(new Error("disk"));
    await inFlight;
    mockedInvoke.mockClear();
    await commitDraft(KEY);
    expect(writes().map(([, args]) => (args as { value: unknown }).value)).toEqual([110]);
  });

  test("E: a normalised value on disk is not left different from memory", async () => {
    let settle!: (value: unknown) => void;
    mockedInvoke.mockImplementationOnce(() => new Promise((resolve) => (settle = resolve)));
    const { previewSetting, commitDraft, setSetting } = useSettingsStore.getState();
    const inFlight = setSetting(KEY, 110);
    await Promise.resolve();
    await Promise.resolve();
    previewSetting(KEY, 130);
    previewSetting(KEY, 110);
    settle(105); // the backend stored 105
    await inFlight;
    mockedInvoke.mockClear();
    await commitDraft(KEY);
    expect(writes().map(([, args]) => (args as { value: unknown }).value)).toEqual([110]);
    expect(useSettingsStore.getState().settings[KEY]).toBe(110);
  });
});
