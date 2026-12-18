// @vitest-environment jsdom
// The shared takeover prompt: asks once, only while the plugin runs and core can control it, and
// turns the plugin off only on yes.
import { afterEach, describe, expect, it, vi } from "vite-plus/test";
import {
  setCommunityPluginControl,
  setRunningCommunityPlugins,
  subscribeCommunityPlugins,
} from "@/lib/community-plugins";
import { offerPluginTakeover } from "@/lib/plugin-takeover";

afterEach(() => {
  setRunningCommunityPlugins([]);
  setCommunityPluginControl(null);
});

// the REAL keyed `confirmAction`, over a native `ask` the test answers
const ask = vi.hoisted(() => vi.fn(async (): Promise<boolean> => true));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask, open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }));

function setup(yes = true, setEnabled = vi.fn(async () => {})) {
  localStorage.clear();
  ask.mockReset();
  ask.mockImplementation(async () => yes);
  setRunningCommunityPlugins(["p"]);
  setCommunityPluginControl({ setEnabled });
  const offer = { pluginId: "p", askedKey: "asked-p", message: "Turn off?", title: "Plugin P" };
  return { offer, setEnabled };
}

describe("offerPluginTakeover", () => {
  it("asks once, remembers, and turns the plugin off on yes", async () => {
    const { offer, setEnabled } = setup();
    expect(await offerPluginTakeover(offer)).toBe(true);
    expect(setEnabled).toHaveBeenCalledWith("p", false);
    expect(await offerPluginTakeover(offer)).toBe(false);
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it("leaves the plugin on for no, and does not ask again", async () => {
    const { offer, setEnabled } = setup(false);
    expect(await offerPluginTakeover(offer)).toBe(false);
    expect(setEnabled).not.toHaveBeenCalled();
    expect(await offerPluginTakeover(offer)).toBe(false);
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it("does nothing without the plugin or without control", async () => {
    const { offer } = setup();
    setRunningCommunityPlugins([]);
    expect(await offerPluginTakeover(offer)).toBe(false);
    setRunningCommunityPlugins(["p"]);
    setCommunityPluginControl(null);
    expect(await offerPluginTakeover(offer)).toBe(false);
    expect(ask).not.toHaveBeenCalled();
  });

  it("a repeat while the dialog is open asks nothing and does not mark the question asked; a rejected first asks again next time", async () => {
    const { offer, setEnabled } = setup();
    let fail!: (e: unknown) => void;
    ask.mockImplementationOnce(() => new Promise<boolean>((_, reject) => (fail = reject)));
    const first = offerPluginTakeover(offer);
    expect(await offerPluginTakeover(offer)).toBe(false);
    expect(ask).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem(offer.askedKey)).toBeNull();
    fail(new Error("dialog failed"));
    await expect(first).rejects.toThrow("dialog failed");
    expect(localStorage.getItem(offer.askedKey)).toBeNull();
    // the next offer asks again
    expect(await offerPluginTakeover(offer)).toBe(true);
    expect(ask).toHaveBeenCalledTimes(2);
    expect(setEnabled).toHaveBeenCalledTimes(1);
  });

  it("reports a plugin that could not be turned off", async () => {
    const { offer } = setup(
      true,
      vi.fn(async () => {
        throw new Error("no");
      }),
    );
    expect(await offerPluginTakeover(offer)).toBe(false);
  });
});

describe("subscribeCommunityPlugins", () => {
  it("notifies on set and control changes until unsubscribed", () => {
    const fn = vi.fn();
    const off = subscribeCommunityPlugins(fn);
    setRunningCommunityPlugins(["x"]);
    setCommunityPluginControl(null);
    expect(fn).toHaveBeenCalledTimes(2);
    off();
    setRunningCommunityPlugins([]);
    expect(fn).toHaveBeenCalledTimes(2);
  });
});
