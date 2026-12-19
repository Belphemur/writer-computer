import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@/lib/theme", () => ({
  applyTheme: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";
import { useEditorStore } from "../src/stores/editor-store";
import { useSettingsStore } from "../src/stores/settings-store";

const mockedInvoke = vi.mocked(invoke);

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;

  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });

  return { promise, resolve, reject };
}

async function flushMicrotasks() {
  await Promise.resolve();
  await Promise.resolve();
}

describe("autosave", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();

    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [],
      activeTabId: null,
      activeFilePath: null,
    });

    useSettingsStore.setState({
      settings: {
        "files.trim-trailing-whitespace": false,
        "files.insert-final-newline": false,
      },
      isLoaded: true,
    });
  });

  afterEach(async () => {
    await vi.runOnlyPendingTimersAsync();
    vi.useRealTimers();
  });

  test("keeps newer edits dirty until a follow-up save completes", async () => {
    const firstWrite = deferred<{ path: string; modified_at: number }>();
    const secondWrite = deferred<{ path: string; modified_at: number }>();
    const writePayloads: string[] = [];

    mockedInvoke.mockImplementation((command, payload) => {
      if (command === "read_file") {
        return Promise.resolve({
          path: "/test.md",
          content: "initial",
          modified_at: 1,
        });
      }

      if (command === "write_file") {
        writePayloads.push((payload as { content: string }).content);
        return writePayloads.length === 1 ? firstWrite.promise : secondWrite.promise;
      }

      return Promise.resolve(null);
    });

    await useEditorStore.getState().openFile("/test.md");

    useEditorStore.getState().updateContent("/test.md", "first draft");
    expect(writePayloads).toEqual(["first draft"]);

    useEditorStore.getState().updateContent("/test.md", "second draft");
    expect(writePayloads).toEqual(["first draft"]);

    firstWrite.resolve({ path: "/test.md", modified_at: 2 });
    await flushMicrotasks();

    const midSave = useEditorStore.getState().openFiles.get("/test.md");
    expect(midSave?.content).toBe("second draft");
    expect(midSave?.diskContent).toBe("first draft");
    expect(midSave?.isDirty).toBe(true);

    await vi.advanceTimersByTimeAsync(1000);
    expect(writePayloads).toEqual(["first draft", "second draft"]);

    secondWrite.resolve({ path: "/test.md", modified_at: 3 });
    await flushMicrotasks();

    const saved = useEditorStore.getState().openFiles.get("/test.md");
    expect(saved?.content).toBe("second draft");
    expect(saved?.diskContent).toBe("second draft");
    expect(saved?.isDirty).toBe(false);
  });

  test("takes the stamped values into the buffer without a dirty note or a lost edit", async () => {
    const stamped =
      "---\ncreated_at: 2026-12-18T19:42:07Z\nupdated_at: 2026-12-18T19:42:07Z\n---\nfirst draft";
    mockedInvoke.mockImplementation((command) => {
      if (command === "read_file") {
        return Promise.resolve({ path: "/test.md", content: "initial", modified_at: 1 });
      }
      if (command === "write_file") {
        return Promise.resolve({ path: "/test.md", modified_at: 2, written: stamped });
      }
      return Promise.resolve(null);
    });

    await useEditorStore.getState().openFile("/test.md");
    useEditorStore.getState().updateContent("/test.md", "first draft");
    await flushMicrotasks();

    const saved = useEditorStore.getState().openFiles.get("/test.md");
    expect(saved?.diskContent).toBe(stamped);
    expect(saved?.isDirty).toBe(false);
    // the body is the editor's and untouched; the two values are in the front matter
    expect(saved?.content).toBe("first draft");
    expect(saved?.frontmatter).toBe(
      "created_at: 2026-12-18T19:42:07Z\nupdated_at: 2026-12-18T19:42:07Z",
    );
  });

  test("text typed while a stamped save is in flight is kept and still saved", async () => {
    const write = deferred<{ path: string; modified_at: number; written?: string }>();
    const sent: string[] = [];
    mockedInvoke.mockImplementation((command, payload) => {
      if (command === "read_file") {
        return Promise.resolve({ path: "/test.md", content: "initial", modified_at: 1 });
      }
      if (command === "write_file") {
        sent.push((payload as { content: string }).content);
        return sent.length === 1
          ? write.promise
          : Promise.resolve({ path: "/test.md", modified_at: 3 });
      }
      return Promise.resolve(null);
    });

    await useEditorStore.getState().openFile("/test.md");
    useEditorStore.getState().updateContent("/test.md", "first draft");
    useEditorStore.getState().updateContent("/test.md", "first draft, and more");
    write.resolve({
      path: "/test.md",
      modified_at: 2,
      written: "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nfirst draft",
    });
    await flushMicrotasks();

    const mid = useEditorStore.getState().openFiles.get("/test.md");
    expect(mid?.content).toBe("first draft, and more");
    expect(mid?.isDirty).toBe(true);
    expect(mid?.frontmatter).toBe("updated_at: 2026-12-18T19:42:07Z");
    await vi.advanceTimersByTimeAsync(1000);
    // the follow-up save carries the typed text with the stamped value
    expect(sent[1]).toBe("---\nupdated_at: 2026-12-18T19:42:07Z\n---\nfirst draft, and more");
  });

  test("a plain markSaved (git's apply) leaves the buffer's two values alone", async () => {
    mockedInvoke.mockImplementation((command) =>
      command === "read_file"
        ? Promise.resolve({
            path: "/test.md",
            content: "---\nupdated_at: 2026-12-01T00:00:00Z\n---\nbody",
            modified_at: 1,
          })
        : Promise.resolve(null),
    );
    await useEditorStore.getState().openFile("/test.md");
    const before = useEditorStore.getState().openFiles.get("/test.md")?.frontmatter;
    useEditorStore
      .getState()
      .markSaved("/test.md", "---\nupdated_at: 2030-01-01T00:00:00Z\n---\nbody", false);
    expect(useEditorStore.getState().openFiles.get("/test.md")?.frontmatter).toBe(before);
  });
});
