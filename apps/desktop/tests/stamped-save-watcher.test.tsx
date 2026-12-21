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

describe("the watcher after Writer's stamper stamped an outside edit", () => {
  const OPENED = "---\nupdated_at: 2026-12-10T09:00:00Z\n---\nfirst draft";
  const STAMP = "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nfirst draft";

  async function open(onDisk: () => string) {
    vi.mocked(invoke).mockImplementation((command) =>
      command === "read_file"
        ? Promise.resolve({ path: "/vault/a.md", content: onDisk(), modified_at: 1 })
        : Promise.resolve(null),
    );
    await useEditorStore.getState().openFile("/vault/a.md");
  }

  /** Unsaved typing, with no save started (the debounce has not fired). */
  const type = (content: string) =>
    useEditorStore.setState((state) => {
      const files = new Map(state.openFiles);
      files.set("/vault/a.md", { ...files.get("/vault/a.md")!, content, isDirty: true });
      return { openFiles: files };
    });

  const changed = async () => {
    handlers.get("fs:file-changed")!({
      payload: { path: "/vault/a.md", kind: "modified", workspace: { root: "/vault", epoch: 3 } },
    });
    await vi.advanceTimersByTimeAsync(10);
  };

  it("takes the two values in place without reloading a clean note", async () => {
    let disk = OPENED;
    await open(() => disk);
    const version = useEditorStore.getState().openFiles.get("/vault/a.md")!.reloadVersion;
    disk = STAMP;
    await changed();
    const file = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(file.reloadVersion).toBe(version);
    expect(file.diskContent).toBe(STAMP);
    expect(file.frontmatter).toContain("2026-12-18T19:42:07Z");
    expect(file.isDirty).toBe(false);
  });

  it("keeps the unsaved typing of a dirty note and the save that is pending", async () => {
    let disk = OPENED;
    await open(() => disk);
    // typed, and the save has not started: the note is dirty when the stamp arrives
    type("first draft, typed since");
    disk = STAMP;
    await changed();
    const file = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(file.content).toBe("first draft, typed since");
    expect(file.isDirty).toBe(true);
    expect(file.diskContent).toBe(STAMP);
    expect(file.frontmatter).toContain("2026-12-18T19:42:07Z");
  });

  it("still reloads a note another program really edited", async () => {
    let disk = OPENED;
    await open(() => disk);
    type("typed");
    disk = STAMP.replace("first draft", "someone else wrote this");
    await changed();
    const file = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(file.content).toBe("someone else wrote this");
    expect(file.isDirty).toBe(false);
  });

  it.each([
    ["CRLF", "\r\n", ""],
    ["a BOM", "\n", "\uFEFF"],
  ])("keeps the unsaved typing of a dirty note with %s line ends or mark", async (_n, eol, bom) => {
    const mk = (stamp: string, body: string) =>
      `${bom}---${eol}updated_at: ${stamp}${eol}---${eol}${body}`;
    let disk = mk("2026-12-10T09:00:00Z", "first draft");
    await open(() => disk);
    type("first draft, typed since");
    disk = mk("2026-12-18T19:42:07Z", "first draft");
    await changed();
    const file = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(file.content).toBe("first draft, typed since");
    expect(file.isDirty).toBe(true);
    expect(file.diskContent).toBe(disk);
  });

  it("keeps the typing of a note both windows hold when the other window's stamp arrives", async () => {
    // this window typed; the other window's save or Writer's stamp changed only the keys on disk;
    // the buffer here takes them and the pending save stands
    let disk = OPENED;
    await open(() => disk);
    type("typed in this window");
    disk = STAMP;
    await changed();
    // and the stamp that follows (a second one) is taken the same way, still without a reload
    disk = STAMP.replace("19:42:07", "19:43:00");
    await changed();
    const file = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(file.content).toBe("typed in this window");
    expect(file.isDirty).toBe(true);
    expect(file.diskContent).toBe(disk);
  });

  it("ignores an event whose read came back after a save of the buffer landed", async () => {
    let disk = OPENED;
    await open(() => disk);
    // the outside edit the event is about; the read is slow
    let release: (v: unknown) => void = () => {};
    vi.mocked(invoke).mockImplementation((command) =>
      command === "read_file"
        ? new Promise((res) => {
            release = res;
          })
        : Promise.resolve(null),
    );
    handlers.get("fs:file-changed")!({
      payload: { path: "/vault/a.md", kind: "modified", workspace: { root: "/vault", epoch: 3 } },
    });
    await vi.advanceTimersByTimeAsync(1);
    // a save of the buffer completes meanwhile: the disk now holds the buffer's text
    useEditorStore.setState((state) => {
      const files = new Map(state.openFiles);
      const f = files.get("/vault/a.md")!;
      files.set("/vault/a.md", { ...f, diskContent: "---\n---\nsaved by this window" });
      return { openFiles: files };
    });
    const version = useEditorStore.getState().openFiles.get("/vault/a.md")!.reloadVersion;
    release({ path: "/vault/a.md", content: "someone else wrote this", modified_at: 5 });
    await vi.advanceTimersByTimeAsync(10);
    const file = useEditorStore.getState().openFiles.get("/vault/a.md")!;
    expect(file.reloadVersion, "the stale read reloaded nothing").toBe(version);
    expect(file.diskContent).toBe("---\n---\nsaved by this window");
  });

  it("holds the pending save while the outside edit is read, so it cannot overwrite it", async () => {
    const { isSaveHeld } = await import("../src/lib/save");
    let disk = OPENED;
    await open(() => disk);
    let release: (v: unknown) => void = () => {};
    vi.mocked(invoke).mockImplementation((command) =>
      command === "read_file"
        ? new Promise((res) => {
            release = res;
          })
        : Promise.resolve(null),
    );
    handlers.get("fs:file-changed")!({
      payload: { path: "/vault/a.md", kind: "modified", workspace: { root: "/vault", epoch: 3 } },
    });
    await vi.advanceTimersByTimeAsync(1);
    expect(isSaveHeld("/vault/a.md")).toBe(true);
    disk = STAMP.replace("first draft", "someone else wrote this");
    release({ path: "/vault/a.md", content: disk, modified_at: 5 });
    await vi.advanceTimersByTimeAsync(10);
    expect(isSaveHeld("/vault/a.md")).toBe(false);
    expect(useEditorStore.getState().openFiles.get("/vault/a.md")!.content).toBe(
      "someone else wrote this",
    );
  });

  it("reads again after a second event instead of dropping it behind the first read", async () => {
    let disk = OPENED;
    await open(() => disk);
    const replies: Array<(v: unknown) => void> = [];
    vi.mocked(invoke).mockImplementation((command) =>
      command === "read_file"
        ? new Promise((res) => {
            replies.push(res);
          })
        : Promise.resolve(null),
    );
    const fire = () =>
      handlers.get("fs:file-changed")!({
        payload: { path: "/vault/a.md", kind: "modified", workspace: { root: "/vault", epoch: 3 } },
      });
    fire();
    await vi.advanceTimersByTimeAsync(1);
    fire(); // while the first read is out
    await vi.advanceTimersByTimeAsync(1);
    expect(replies.length, "one read at a time").toBe(1);
    replies[0]({ path: "/vault/a.md", content: STAMP, modified_at: 2 });
    await vi.advanceTimersByTimeAsync(10);
    expect(replies.length, "the second event is read after the first").toBe(2);
    const real = STAMP.replace("first draft", "someone else wrote this");
    replies[1]({ path: "/vault/a.md", content: real, modified_at: 3 });
    await vi.advanceTimersByTimeAsync(10);
    expect(useEditorStore.getState().openFiles.get("/vault/a.md")!.content).toBe(
      "someone else wrote this",
    );
  });
});
