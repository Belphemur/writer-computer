// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@/lib/theme", () => ({ applyTheme: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const handlers = new Map<string, (event: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(name, handler);
    return Promise.resolve(() => {});
  }),
}));

import { invoke } from "@tauri-apps/api/core";
import { useFileWatcher } from "../src/hooks/use-file-watcher";
import { useEditorStore } from "../src/stores/editor-store";
import { useSettingsStore } from "../src/stores/settings-store";
import { useWorkspaceStore } from "../src/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function Probe() {
  useFileWatcher();
  return null;
}

const STAMPED = "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nfirst draft";
let root: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.useFakeTimers();
  handlers.clear();
  useWorkspaceStore.setState({ root: "/vault", workspaceEpoch: 3 });
  useSettingsStore.setState({
    settings: { "files.trim-trailing-whitespace": false, "files.insert-final-newline": false },
    isLoaded: true,
  });
  useEditorStore.setState({
    openFiles: new Map(),
    tabs: [],
    activeTabId: null,
    activeFilePath: null,
  });
  root = createRoot(document.createElement("div"));
  await act(async () => root.render(<Probe />));
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.useRealTimers();
});

describe("the watcher after a stamped save", () => {
  it("does not reload the note: the disk now equals what the editor holds as saved", async () => {
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "read_file") {
        return Promise.resolve({
          path: "/vault/a.md",
          content: useEditorStore.getState().openFiles.get("/vault/a.md")?.diskContent ?? "initial",
          modified_at: 1,
        });
      }
      if (command === "write_file") {
        return Promise.resolve({ path: "/vault/a.md", modified_at: 2, written: STAMPED });
      }
      return Promise.resolve(null);
    });
    await useEditorStore.getState().openFile("/vault/a.md");
    useEditorStore.getState().updateContent("/vault/a.md", "first draft");
    await vi.advanceTimersByTimeAsync(10);
    const saved = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(saved.diskContent).toBe(STAMPED);
    const version = saved.reloadVersion;
    // the file changes on disk (the app's own write, as the watcher reports it): the disk holds
    // the stamped text, which is what the editor holds as saved
    vi.mocked(invoke).mockImplementation((command) =>
      command === "read_file"
        ? Promise.resolve({ path: "/vault/a.md", content: STAMPED, modified_at: 2 })
        : Promise.resolve(null),
    );
    handlers.get("fs:file-changed")!({
      payload: { path: "/vault/a.md", kind: "modified", workspace: { root: "/vault", epoch: 3 } },
    });
    await vi.advanceTimersByTimeAsync(10);
    const after = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(after.reloadVersion).toBe(version);
    expect(after.content).toBe("first draft");
    expect(after.isDirty).toBe(false);
  });
});
