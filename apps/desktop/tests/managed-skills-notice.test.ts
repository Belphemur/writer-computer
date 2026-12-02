// The skills migration notice: pulled from Rust on mount and on a nudge, shown once.
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const invokeMock = vi.hoisted(() => vi.fn());
const listeners = vi.hoisted(() => [] as Array<() => void>);
const showNotice = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (_e: string, fn: () => void) => {
    listeners.push(fn);
    return () => {};
  }),
}));
vi.mock("@/components/editor-area/editor-notice-store", () => ({
  showEditorNotice: showNotice,
}));

import { followSkillsMigration, migrationText } from "@/lib/managed-skills";

const flush = () => new Promise((r) => setTimeout(r, 0));

describe("skills migration notice", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    showNotice.mockReset();
    listeners.length = 0;
  });

  it("shows a notice that was ready before the page mounted, once", async () => {
    // Rust hands the pending notice out once: the first ask gets it, later asks get null
    invokeMock.mockResolvedValueOnce(3).mockResolvedValue(null);
    followSkillsMigration();
    await flush();
    expect(invokeMock).toHaveBeenCalledWith("take_skills_notice");
    expect(showNotice).toHaveBeenCalledTimes(1);
    expect(showNotice).toHaveBeenCalledWith(migrationText(3));
    // the nudge that follows asks again and finds nothing
    listeners.forEach((fn) => fn());
    await flush();
    expect(showNotice).toHaveBeenCalledTimes(1);
  });

  it("shows a notice that arrives after mount, on the nudge", async () => {
    invokeMock.mockResolvedValueOnce(null).mockResolvedValueOnce(2);
    followSkillsMigration();
    await flush();
    expect(showNotice).not.toHaveBeenCalled();
    listeners.forEach((fn) => fn());
    await flush();
    expect(showNotice).toHaveBeenCalledWith(migrationText(2));
  });
});
