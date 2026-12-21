import { describe, expect, it, vi } from "vite-plus/test";

const invoke = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { createTauriVaultIo, statFromProbe } from "../web/host/api/vault-io-tauri";

describe("the vault's rename", () => {
  it("is the app's one rename, also for a plugin's own file in .obsidian", async () => {
    const io = createTauriVaultIo("/vault", "v");
    await io.rename(".obsidian/plugins/x/data.tmp", ".obsidian/plugins/x/data.json");
    await io.rename("Notes/a.md", "Notes/b.md");
    expect(invoke).toHaveBeenCalledWith("relocate_entry", {
      oldPath: "/vault/.obsidian/plugins/x/data.tmp",
      newPath: "/vault/.obsidian/plugins/x/data.json",
    });
    expect(invoke).toHaveBeenCalledWith("relocate_entry", {
      oldPath: "/vault/Notes/a.md",
      newPath: "/vault/Notes/b.md",
    });
    expect(invoke).not.toHaveBeenCalledWith("rename_entry", expect.anything());
  });
});

describe("a write returns the text that reached the disk", () => {
  it("uses the backend's written text when it differs from the text sent", async () => {
    invoke.mockClear();
    invoke.mockResolvedValueOnce({
      path: "/vault/a.md",
      modified_at: 1,
      written: "---\nupdated_at: 2026-12-18T12:00:00Z\n---\nbody",
    } as never);
    const io = createTauriVaultIo("/vault", "v");
    expect(await io.writeText("a.md", "body")).toBe(
      "---\nupdated_at: 2026-12-18T12:00:00Z\n---\nbody",
    );
    expect(invoke).toHaveBeenCalledWith("write_file", { path: "/vault/a.md", content: "body" });
  });
  it("falls back to the text sent when the backend stamped nothing", async () => {
    invoke.mockClear();
    invoke.mockResolvedValueOnce({ path: "/vault/a.md", modified_at: 1 } as never);
    const io = createTauriVaultIo("/vault", "v");
    expect(await io.writeText("a.md", "body")).toBe("body");
  });
});

describe("statFromProbe", () => {
  it("reports folders the directory listing hides as folders", () => {
    expect(statFromProbe({ exists: true, is_file: false, is_dir: true, size: null }).type).toBe(
      "folder",
    );
  });
  it("reports files with their size, and unknown entries as empty files", () => {
    expect(statFromProbe({ exists: true, is_file: true, is_dir: false, size: 12 })).toMatchObject({
      type: "file",
      size: 12,
    });
    expect(statFromProbe(undefined)).toMatchObject({ type: "file", size: 0 });
  });
});
