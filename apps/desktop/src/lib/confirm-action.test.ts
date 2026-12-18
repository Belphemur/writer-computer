import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({ ask: vi.fn(), open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: h.ask, open: h.open, save: h.save }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }));

import { confirmAction, pickPath, pickSavePath } from "@/lib/tauri";

/** A native dialog the test answers itself. */
function dialogs() {
  const open: ((answer: boolean) => void)[] = [];
  h.ask.mockImplementation(
    () =>
      new Promise<boolean>((resolve) => {
        open.push(resolve);
      }),
  );
  return open;
}

describe("confirmAction", () => {
  beforeEach(() => h.ask.mockReset());

  it("returns the same promise for a key that is open, and a new dialog after it settles", async () => {
    const open = dialogs();
    const first = confirmAction("m", "t", "k");
    const second = confirmAction("m", "t", "k");
    expect(second).toBe(first);
    expect(h.ask).toHaveBeenCalledTimes(1);
    open[0]!(true);
    await expect(first).resolves.toBe(true);
    const third = confirmAction("m", "t", "k");
    expect(third).not.toBe(first);
    expect(h.ask).toHaveBeenCalledTimes(2);
    open[1]!(false);
    await expect(third).resolves.toBe(false);
  });

  it("asks separately for another key", async () => {
    const open = dialogs();
    void confirmAction("m", "t", "a");
    void confirmAction("m", "t", "b");
    expect(h.ask).toHaveBeenCalledTimes(2);
    open.forEach((resolve) => resolve(false));
  });

  it("the pickers are one per key too, and the open one's answer is shared", async () => {
    let answer!: (path: string | null) => void;
    h.open.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
    const first = pickPath("pick", { title: "x" });
    const second = pickPath("pick", { title: "x" });
    expect(second).toBe(first);
    expect(h.open).toHaveBeenCalledTimes(1);
    expect(h.open.mock.calls[0]![0]).toMatchObject({ multiple: false });
    answer("/a");
    await expect(first).resolves.toBe("/a");
    h.save.mockResolvedValue(null);
    await expect(pickSavePath("save", {})).resolves.toBeNull();
    await expect(pickSavePath("save", {})).resolves.toBeNull();
    expect(h.save).toHaveBeenCalledTimes(2);
  });
});
