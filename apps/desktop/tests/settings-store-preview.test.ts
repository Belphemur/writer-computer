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
    vi.clearAllMocks();
    mockedInvoke.mockImplementation((_command, args) =>
      Promise.resolve((args as { value?: unknown } | undefined)?.value ?? null),
    );
    useSettingsStore.setState({ settings: { [KEY]: 100 }, isLoaded: true });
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

  test("an uncommitted preview is replaced by the persisted value on reconcile", async () => {
    const { previewSetting, setSetting } = useSettingsStore.getState();
    const pending = setSetting(KEY, 110);
    previewSetting(KEY, 170);
    await pending;
    expect(useSettingsStore.getState().settings[KEY]).toBe(110);
    expect(applyCssVarBindings).toHaveBeenLastCalledWith(useSettingsStore.getState().settings);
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
});
