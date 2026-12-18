// A double click on "Export CSV" opens one save dialog and writes the file once, to the path of
// the one answer (`writer-dialogs` skill, rule 1).
import { describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({ save: vi.fn(), invoke: vi.fn(async () => ({})) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(), open: vi.fn(), save: h.save }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: h.invoke, convertFileSrc: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));

import { exportResultsAsCsv } from "../web/view/results-actions";

const RESULT = { columns: [], rows: [] } as never;

describe("exportResultsAsCsv", () => {
  it("a second export of the same view while the dialog is open writes nothing", async () => {
    let answer!: (path: string | null) => void;
    h.save.mockImplementation(() => new Promise((resolve) => (answer = resolve)));
    const first = exportResultsAsCsv(RESULT, 0, "a.csv", null, "A.base");
    const second = exportResultsAsCsv(RESULT, 0, "a.csv", null, "A.base");
    expect(h.save).toHaveBeenCalledTimes(1);
    await expect(second).resolves.toBeNull();
    answer("/out/a.csv");
    await expect(first).resolves.toBe("/out/a.csv");
    const writes = h.invoke.mock.calls.filter((c) => (c as unknown[])[0] === "write_file");
    expect(writes).toHaveLength(1);
  });
});
