// @vitest-environment jsdom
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
  beforeEach(() => {
    h.ask.mockReset();
  });

  it("a repeat while the key is open is not asked: false, one dialog, the first answer acts", async () => {
    const open = dialogs();
    const first = confirmAction("m", "t", "k");
    const second = confirmAction("m", "t", "k");
    expect(h.ask).toHaveBeenCalledTimes(1);
    await expect(second).resolves.toBe(false);
    open[0]!(true);
    await expect(first).resolves.toBe(true);
    // after it settles a new dialog may open
    const third = confirmAction("m", "t", "k");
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

  it("the pickers are one per key too: a repeat gets null and only the first caller has a path", async () => {
    let answer!: (path: string | null) => void;
    h.open.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
    const first = pickPath("pick", { title: "x" });
    const second = pickPath("pick", { title: "x" });
    expect(h.open).toHaveBeenCalledTimes(1);
    expect(h.open.mock.calls[0]![0]).toMatchObject({ multiple: false });
    await expect(second).resolves.toBeNull();
    answer("/a");
    await expect(first).resolves.toBe("/a");
    h.save.mockResolvedValue(null);
    await expect(pickSavePath("save", {})).resolves.toBeNull();
    await expect(pickSavePath("save", {})).resolves.toBeNull();
    expect(h.save).toHaveBeenCalledTimes(2);
  });
});
