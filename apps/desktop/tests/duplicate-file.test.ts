import { beforeEach, expect, test, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({
  readFile: vi.fn(async () => ({ path: "/v/a.md", content: "on disk", modified_at: 0 })),
  duplicateFile: vi.fn(async () => "/v/a copy.md"),
  open: null as null | Record<string, unknown>,
}));
vi.mock("@/lib/tauri", () => ({ readFile: h.readFile, duplicateFile: h.duplicateFile }));
vi.mock("@/hooks/editor-api", () => ({ getOpenFile: () => h.open }));

import { duplicateFile } from "@/components/sidebar/duplicate-file";

beforeEach(() => {
  vi.clearAllMocks();
  h.open = null;
});

test("a file on disk is copied as it is, under the name Rust answers", async () => {
  expect(await duplicateFile("/v/a.md")).toBe("/v/a copy.md");
  expect(h.duplicateFile).toHaveBeenCalledWith("/v/a.md", "on disk");
});

test("unsaved text is what the copy holds", async () => {
  h.open = { isDirty: true, isLoading: false, frontmatter: null, content: "typed" };
  await duplicateFile("/v/a.md");
  expect(h.duplicateFile).toHaveBeenCalledWith("/v/a.md", "typed");
  expect(h.readFile).not.toHaveBeenCalled();
});
