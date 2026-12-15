import { beforeEach, describe, expect, test, vi } from "vite-plus/test";

// Mock the tauri API before importing stores
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@/lib/theme", () => ({
  applyTheme: vi.fn(),
  applyCssVarBindings: vi.fn(),
}));

import { invoke } from "@tauri-apps/api/core";
import { useEditorStore } from "../src/stores/editor-store";
import { openPluginViewTab, openSettings } from "../src/hooks/editor-api";
import { noteLabel } from "../src/lib/note-title";
import { useSettingsStore } from "../src/stores/settings-store";
import { useUIStore } from "../src/stores/ui-store";
import { useWorkspaceStore } from "../src/stores/workspace-store";
import { toggleSidebar } from "../src/hooks/use-sidebar";
import { toggleTheme } from "../src/hooks/use-theme";
import { createPendingOpenDrainer, handleOpenPayload } from "../src/hooks/use-open-drop";
import {
  canNavigateBack,
  canNavigateForward,
  getEditorSessionSnapshot,
} from "../src/stores/editor-store";
import { openPath, openPathAtAnchor } from "../src/lib/link-activation";
import { registerAnchorReveal, takePendingAnchor } from "../src/lib/pending-anchor";
// Side-effect: registers the subscription that re-points the standalone
// single-file watcher whenever the active file changes in a compact window.
import "../src/lib/standalone-watch";

const mockedInvoke = vi.mocked(invoke);

function tabPaths() {
  return useEditorStore
    .getState()
    .tabs.flatMap((tab) => (tab.location.kind === "file" ? [tab.location.path] : []));
}

function makeFileTab(id: string, currentPath: string) {
  return {
    id,
    location: { kind: "file" as const, path: currentPath },
    back: [],
    forward: [],
  };
}

function createDeferred<T>() {
  let resolvePromise: (value: T) => void = () => {};
  const promise = new Promise<T>((resolve) => {
    resolvePromise = resolve;
  });
  return {
    promise,
    resolve(value: T) {
      resolvePromise(value);
    },
  };
}

describe("workspace-store", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useWorkspaceStore.setState({
      root: null,
      workspaceGeneration: 0,
      chromeMode: "workspace",
      directoryCache: new Map(),
      expandedDirs: new Set(),
      pinnedFiles: [],
      sidebarMetadataVersion: 0,
      recentWorkspaces: [],
      fileCount: 0,
    });
  });

  test("openWorkspace sets root and loads entries", async () => {
    mockedInvoke.mockImplementation(async (cmd: string) => {
      if (cmd === "open_workspace") return { root: "/test", name: "test", file_count: 2 };
      if (cmd === "read_directory")
        return [{ name: "hello.md", path: "/test/hello.md", is_dir: false }];
      if (cmd === "get_recent_workspaces") return ["/test"];
      return null;
    });

    await useWorkspaceStore.getState().openWorkspace("/test");

    expect(useWorkspaceStore.getState().root).toBe("/test");
    expect(useWorkspaceStore.getState().fileCount).toBe(2);
    expect(useWorkspaceStore.getState().directoryCache.has("/test")).toBe(true);
    expect(useWorkspaceStore.getState().recentWorkspaces).toEqual(["/test"]);
    expect(useEditorStore.getState().tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
  });

  test("toggleDirectory expands and collapses", async () => {
    mockedInvoke.mockResolvedValue([{ name: "file.md", path: "/test/dir/file.md", is_dir: false }]);

    useWorkspaceStore.setState({
      root: "/test",
      directoryCache: new Map(),
      expandedDirs: new Set(),
    });

    // Expand
    await useWorkspaceStore.getState().toggleDirectory("/test/dir");
    expect(useWorkspaceStore.getState().expandedDirs.has("/test/dir")).toBe(true);
    expect(useWorkspaceStore.getState().directoryCache.has("/test/dir")).toBe(true);

    // Collapse
    await useWorkspaceStore.getState().toggleDirectory("/test/dir");
    expect(useWorkspaceStore.getState().expandedDirs.has("/test/dir")).toBe(false);
  });

  test("refreshDirectory discards results after the workspace changes", async () => {
    const read = createDeferred<unknown>();
    mockedInvoke.mockImplementation((command: string) =>
      command === "read_directory" ? read.promise : Promise.resolve(null),
    );
    useWorkspaceStore.setState({ root: "/old", directoryCache: new Map() });

    const refresh = useWorkspaceStore.getState().refreshDirectory("/old");
    useWorkspaceStore.setState({
      root: "/new",
      directoryCache: new Map([["/new", []]]),
    });
    read.resolve([]);
    await refresh;

    expect(useWorkspaceStore.getState().directoryCache.has("/old")).toBe(false);
    expect(useWorkspaceStore.getState().directoryCache.has("/new")).toBe(true);
  });

  test("refreshDirectory discards ABA results after the same root is reopened", async () => {
    const read = createDeferred<unknown>();
    mockedInvoke.mockImplementation((command: string) =>
      command === "read_directory" ? read.promise : Promise.resolve(null),
    );
    useWorkspaceStore.setState({
      root: "/workspace",
      workspaceGeneration: 1,
      directoryCache: new Map(),
    });

    const refresh = useWorkspaceStore.getState().refreshDirectory("/workspace");
    useWorkspaceStore.setState({
      root: "/workspace",
      workspaceGeneration: 3,
      directoryCache: new Map([["/workspace", []]]),
    });
    read.resolve([{ name: "stale.md" }]);
    await refresh;

    expect(useWorkspaceStore.getState().directoryCache.get("/workspace")).toEqual([]);
  });

  test("updateEntryModifiedAt patches one cached file and leaves other folders untouched", () => {
    const entry = (path: string, modified_at: number) => ({
      name: path.slice(path.lastIndexOf("/") + 1),
      path,
      is_dir: false,
      is_markdown: true,
      modified_at,
      created_at: 0,
      title: null,
    });
    const other = [entry("/other/z.md", 1)];
    const before = new Map([
      ["/test", [entry("/test/a.md", 1), entry("/test/b.md", 1)]],
      ["/other", other],
    ]);
    useWorkspaceStore.setState({ directoryCache: before });

    useWorkspaceStore.getState().updateEntryModifiedAt("/test/b.md", 5);

    const after = useWorkspaceStore.getState().directoryCache;
    expect(after).not.toBe(before);
    expect(after.get("/test")?.map((e) => e.modified_at)).toEqual([1, 5]);
    expect(after.get("/other")).toBe(other);

    // Unchanged timestamp and unknown paths are no-ops that keep the same Map.
    useWorkspaceStore.getState().updateEntryModifiedAt("/test/b.md", 5);
    useWorkspaceStore.getState().updateEntryModifiedAt("/missing/c.md", 9);
    expect(useWorkspaceStore.getState().directoryCache).toBe(after);
  });

  test("invalidatePath removes from cache", () => {
    useWorkspaceStore.setState({
      directoryCache: new Map([
        [
          "/test",
          [
            {
              name: "a.md",
              path: "/test/a.md",
              is_dir: false,
              is_markdown: true,
              modified_at: 0,
              created_at: 0,
              title: null,
            },
          ],
        ],
      ]),
    });

    useWorkspaceStore.getState().invalidatePath("/test");
    expect(useWorkspaceStore.getState().directoryCache.has("/test")).toBe(false);
  });

  test("togglePinnedFile adds and removes workspace file paths", () => {
    useWorkspaceStore.setState({ root: "/test", pinnedFiles: [] });

    useWorkspaceStore.getState().togglePinnedFile("/test/a.md");
    expect(useWorkspaceStore.getState().pinnedFiles).toEqual(["/test/a.md"]);

    useWorkspaceStore.getState().togglePinnedFile("/test/a.md");
    expect(useWorkspaceStore.getState().pinnedFiles).toEqual([]);
  });

  test("togglePinnedFile ignores paths outside the workspace", () => {
    useWorkspaceStore.setState({ root: "/test", pinnedFiles: [] });

    useWorkspaceStore.getState().togglePinnedFile("/elsewhere/a.md");

    expect(useWorkspaceStore.getState().pinnedFiles).toEqual([]);
  });

  test("rewritePinnedPath updates pinned files below renamed folders", () => {
    useWorkspaceStore.setState({
      root: "/test",
      pinnedFiles: ["/test/old/a.md", "/test/old/nested/b.md", "/test/keep.md"],
    });

    useWorkspaceStore.getState().rewritePinnedPath("/test/old", "/test/new");

    expect(useWorkspaceStore.getState().pinnedFiles).toEqual([
      "/test/new/a.md",
      "/test/new/nested/b.md",
      "/test/keep.md",
    ]);
  });
});

describe("editor-store", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [],
      closedTabs: [],
      activeTabId: null,
      activeFilePath: null,
      revealedTab: null,
    });
    useWorkspaceStore.setState({ chromeMode: "workspace" });
  });

  test("openFile loads file and sets active", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test/file.md",
      content: "Hello",
      modified_at: 1000,
    });

    await useEditorStore.getState().openFile("/test/file.md");

    const state = useEditorStore.getState();
    expect(state.activeFilePath).toBe("/test/file.md");
    expect(tabPaths()).toEqual(["/test/file.md"]);
    expect(state.openFiles.get("/test/file.md")?.content).toBe("Hello");
  });

  test("openFile derives title from frontmatter and preserves the body verbatim", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test/file.md",
      content: "---\ntitle: Hello\n---\n\n# Hello\n\nBody",
      modified_at: 1000,
    });

    await useEditorStore.getState().openFile("/test/file.md");

    const file = useEditorStore.getState().openFiles.get("/test/file.md");
    expect(file?.title).toBe("Hello");
    expect(file?.titleSource).toBe("frontmatter");
    expect(file?.content).toBe("\n# Hello\n\nBody");
  });

  test("editing or having an H1 never sets the title: the file name stays the title", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test/Daniel/Notes/2026-08-31 - Spec.md",
      content: "---\ntags: [x]\n---\n# Description\n\nBody",
      modified_at: 1000,
    });
    const path = "/test/Daniel/Notes/2026-08-31 - Spec.md";

    await useEditorStore.getState().openFile(path);
    expect(useEditorStore.getState().openFiles.get(path)?.title).toBe("");

    useEditorStore.getState().updateContent(path, "# Overview\n\nBody");
    const file = useEditorStore.getState().openFiles.get(path);
    expect(file?.title).toBe("");
    expect(file?.titleSource).toBe("none");
  });

  test("updateFrontmatter(path, null) unmounts the frontmatter panel, dirties the file, and drops the title override", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test/file.md",
      content: "---\ntitle: Hello\n---\n\n# From Body\n\nBody",
      modified_at: 1000,
    });
    await useEditorStore.getState().openFile("/test/file.md");

    useEditorStore.getState().updateFrontmatter("/test/file.md", null);

    const file = useEditorStore.getState().openFiles.get("/test/file.md");
    expect(file?.frontmatter).toBeNull();
    expect(file?.isDirty).toBe(true);
    // The frontmatter title was the override; without it the note shows its file name (the
    // body heading is never a title).
    expect(file?.title).toBe("");
    expect(file?.titleSource).toBe("none");
  });

  test("openNewTab appends and activates a launcher tab", () => {
    useEditorStore.getState().openNewTab();

    const state = useEditorStore.getState();
    expect(state.tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
    expect(state.activeFilePath).toBeNull();
  });

  test("ensureLauncherTab creates a launcher when no restored tabs exist", () => {
    useEditorStore.getState().ensureLauncherTab();

    const state = useEditorStore.getState();
    expect(state.tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
    expect(state.activeFilePath).toBeNull();
  });

  test("closeFile removes and activates previous tab", async () => {
    mockedInvoke
      .mockResolvedValueOnce({
        path: "/a.md",
        content: "a",
        modified_at: 1,
      })
      .mockResolvedValueOnce({
        path: "/b.md",
        content: "b",
        modified_at: 2,
      });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");

    useEditorStore.getState().closeFile("/b.md");

    const state = useEditorStore.getState();
    expect(tabPaths()).toEqual(["/a.md"]);
    expect(state.activeFilePath).toBe("/a.md");
    expect(state.openFiles.has("/b.md")).toBe(false);
  });

  test("closing the last tab recreates a launcher tab", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/a.md");
    useEditorStore.getState().closeTab(useEditorStore.getState().activeTabId!);

    const state = useEditorStore.getState();
    expect(state.tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
    expect(state.activeFilePath).toBeNull();
    expect(state.openFiles.size).toBe(0);
  });

  test("navigateToFile updates active tab history", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().navigateToFile("/b.md");

    const [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      location: { kind: "file", path: "/b.md" },
      back: [{ kind: "file", path: "/a.md" }],
      forward: [],
    });
  });

  test("navigateBack and navigateForward use tab-local history", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().navigateToFile("/b.md");
    await useEditorStore.getState().navigateBack();

    let [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      location: { kind: "file", path: "/a.md" },
      forward: [{ kind: "file", path: "/b.md" }],
    });

    await useEditorStore.getState().navigateForward();

    [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      location: { kind: "file", path: "/b.md" },
      back: [{ kind: "file", path: "/a.md" }],
    });
  });

  test("opening a file while a launcher tab is active reuses that tab id", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });

    useEditorStore.getState().openNewTab();
    const launcherTabId = useEditorStore.getState().activeTabId;

    await useEditorStore.getState().openFile("/a.md");

    const [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      id: launcherTabId,
      location: { kind: "file", path: "/a.md" },
    });
    expect(useEditorStore.getState().activeTabId).toBe(launcherTabId);
  });

  test("opening an already-open file from a launcher tab creates a duplicate file tab", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/a.md");
    useEditorStore.getState().openNewTab();

    await useEditorStore.getState().openFile("/a.md");

    expect(tabPaths()).toEqual(["/a.md", "/a.md"]);
  });

  test("navigateToFile is a no-op on launcher tabs until a file is chosen", async () => {
    useEditorStore.getState().openNewTab();

    await useEditorStore.getState().navigateBack();
    await useEditorStore.getState().navigateForward();

    expect(useEditorStore.getState().tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
    expect(useEditorStore.getState().activeFilePath).toBeNull();
  });

  test("setActiveFile switches active file", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");

    useEditorStore.getState().setActiveFile("/a.md");
    expect(useEditorStore.getState().activeFilePath).toBe("/a.md");
  });

  test("updateContent marks file as dirty", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test.md",
      content: "original",
      modified_at: 1,
    });

    await useEditorStore.getState().openFile("/test.md");
    useEditorStore.getState().updateContent("/test.md", "modified");

    const file = useEditorStore.getState().openFiles.get("/test.md");
    expect(file?.isDirty).toBe(true);
    expect(file?.content).toBe("modified");
  });

  test("markSaved clears dirty flag", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test.md",
      content: "original",
      modified_at: 1,
    });

    await useEditorStore.getState().openFile("/test.md");
    useEditorStore.getState().updateContent("/test.md", "modified");
    useEditorStore.getState().markSaved("/test.md", "modified");

    const file = useEditorStore.getState().openFiles.get("/test.md");
    expect(file?.isDirty).toBe(false);
    expect(file?.diskContent).toBe("modified");
  });

  test("markSaved with shorter content clamps cursorPos", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test.md",
      content: "a]".repeat(50), // 100 chars
      modified_at: 1,
    });

    await useEditorStore.getState().openFile("/test.md");
    // Simulate cursor at position 80
    useEditorStore.getState().updateCursorPos("/test.md", 80);

    // External modification makes file shorter (20 chars)
    useEditorStore.getState().markSaved("/test.md", "short content here!!");

    const file = useEditorStore.getState().openFiles.get("/test.md");
    // cursorPos must be clamped to new content length
    expect(file?.cursorPos).toBeLessThanOrEqual(file!.content.length);
  });

  test("stale cursorPos is clamped on tab switch", async () => {
    mockedInvoke.mockResolvedValue({
      path: "/test.md",
      content: "a".repeat(100),
      modified_at: 1,
    });

    await useEditorStore.getState().openFile("/test.md");
    useEditorStore.getState().updateCursorPos("/test.md", 80);

    // Simulate external modification making file much shorter
    useEditorStore.getState().markSaved("/test.md", "short");

    const file = useEditorStore.getState().openFiles.get("/test.md")!;
    expect(file.cursorPos).toBeLessThanOrEqual(file.content.length);
  });

  test("session snapshots omit launcher tabs", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/a.md");
    useEditorStore.getState().openNewTab();

    const snapshot = getEditorSessionSnapshot(useEditorStore.getState());
    expect(snapshot.tabs).toEqual([
      { location: { kind: "file", path: "/a.md" }, back: [], forward: [] },
    ]);
    expect(snapshot.activeIndex).toBeNull();
  });

  test("openFileInNewTab always creates a fresh tab even when the file is already open", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/a.md");
    expect(tabPaths()).toEqual(["/a.md"]);

    await useEditorStore.getState().openFileInNewTab("/a.md");

    expect(tabPaths()).toEqual(["/a.md", "/a.md"]);
    // The newly created tab should be active.
    const state = useEditorStore.getState();
    const lastTab = state.tabs[state.tabs.length - 1];
    expect(state.activeTabId).toBe(lastTab.id);
  });

  test("openFileInNewTab removes the temporary tab when loading fails", async () => {
    mockedInvoke.mockRejectedValueOnce(new Error("read failed"));

    await expect(useEditorStore.getState().openFileInNewTab("/missing.md")).rejects.toThrow();

    const state = useEditorStore.getState();
    // The failed open should not have left any file tab behind.
    expect(state.tabs.some((tab) => tab.location.kind === "file")).toBe(false);
  });

  test("openFileInNewTab (Open in new tab) places a fresh tab like a link's: after the source, active, with an opener", async () => {
    mockedInvoke.mockResolvedValue({ path: "/x.md", content: "x", modified_at: 9 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");
    const source = useEditorStore.getState().tabs[0]!.id;
    useEditorStore.getState().setActiveTab(source);
    await useEditorStore.getState().openFileInNewTab("/c.md");

    expect(tabPaths()).toEqual(["/a.md", "/c.md", "/b.md"]);
    const state = useEditorStore.getState();
    expect(state.activeTabId).toBe(state.tabs[1]!.id);
    expect(state.tabs[1]!.opener).toBe(source);
    expect(state.revealedTab).toBeNull();
  });

  test("openPath's fresh option (the sidebar's Open in new tab) always makes a fresh tab", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");

    // /b.md is already open, yet the explicit affordance never dedupes: a fresh tab after b.
    const outcome = await openPath("/b.md", "new-tab-active", { fresh: true });

    expect(outcome).toBeUndefined();
    expect(tabPaths()).toEqual(["/a.md", "/b.md", "/b.md"]);
    expect(useEditorStore.getState().activeTabId).toBe(useEditorStore.getState().tabs[2]!.id);
  });

  test("openFileFromLink rejects and removes the fresh tab when loading fails", async () => {
    mockedInvoke.mockRejectedValueOnce(new Error("read failed"));

    await expect(useEditorStore.getState().openFileFromLink("/missing.md")).rejects.toThrow();

    const state = useEditorStore.getState();
    expect(state.tabs.some((tab) => tab.location.kind === "file")).toBe(false);
    // The strip falls back to its lone launcher tab, as any close of the last tab does.
    expect(state.tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
    expect(state.activeTabId).toBe(state.tabs[0]!.id);
    expect(state.activeFilePath).toBeNull();
  });

  test("openFileFromLink dedupes to the pinned tab when the note is open pinned and unpinned", async () => {
    useEditorStore.setState({
      tabs: [
        { ...makeFileTab("p", "/a.md"), pinned: true },
        makeFileTab("u", "/a.md"),
        makeFileTab("b", "/b.md"),
      ],
      activeTabId: "b",
      activeFilePath: "/b.md",
    });

    const background = await useEditorStore
      .getState()
      .openFileFromLink("/a.md", { activate: false });
    expect(background).toBe("existing");
    expect(useEditorStore.getState().revealedTab).toEqual({ tabId: "p" }); // pinned wins
    expect(useEditorStore.getState().activeTabId).toBe("b");

    const activated = await useEditorStore.getState().openFileFromLink("/a.md");
    expect(activated).toBe("existing");
    expect(useEditorStore.getState().activeTabId).toBe("p");
  });

  test("navigateToFile over a pinned tab showing the path reports existing, so a parked anchor is revealed", async () => {
    const reveal = vi.fn(() => true);
    const dispose = registerAnchorReveal(reveal);
    useEditorStore.setState({
      tabs: [{ ...makeFileTab("p", "/n.md"), pinned: true }, makeFileTab("a", "/a.md")],
      activeTabId: "a",
      activeFilePath: "/a.md",
    });

    await openPathAtAnchor("/n.md", "intro", "current", { quiet: true });

    expect(useEditorStore.getState().activeTabId).toBe("p"); // the pinned tab got focused
    expect(reveal).toHaveBeenCalledWith("/n.md", "intro", { quiet: true });
    expect(takePendingAnchor("/n.md")).toBeUndefined(); // never left parked
    dispose();
  });

  test("the plugin API's background open (activate: false) inserts after the active tab and marks the reveal", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/c.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");
    const focusBefore = useEditorStore.getState().activeTabId;

    const outcome = await useEditorStore.getState().openFileFromLink("/c.md", { activate: false });

    expect(outcome).toBe("opened");
    expect(tabPaths()).toEqual(["/a.md", "/b.md", "/c.md"]);
    const state = useEditorStore.getState();
    expect(state.activeTabId).toBe(focusBefore); // `active: false`: the focus stays where it is
    expect(state.activeFilePath).toBe("/b.md");
    expect(state.revealedTab).toEqual({ tabId: state.tabs[2]!.id });
    expect(state.openFiles.get("/c.md")?.content).toBe("c");
  });

  test("a new-tab link open inserts right after the source tab, activates it and remembers the opener", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/c.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");
    const source = useEditorStore.getState().tabs[0]!.id;
    useEditorStore.getState().setActiveTab(source);

    const outcome = await useEditorStore.getState().openFileFromLink("/c.md");

    expect(outcome).toBe("opened");
    expect(tabPaths()).toEqual(["/a.md", "/c.md", "/b.md"]);
    const state = useEditorStore.getState();
    expect(state.activeTabId).toBe(state.tabs[1]!.id);
    expect(state.activeFilePath).toBe("/c.md");
    expect(state.tabs[1]!.opener).toBe(source);
    expect(state.revealedTab).toBeNull(); // activated opens scroll through the active tab
  });

  test("openFileFromLink background reveals an already-open tab and keeps the focus", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/c.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");
    await useEditorStore.getState().openFileInNewTab("/c.md");
    useEditorStore.getState().setActiveTab(useEditorStore.getState().tabs[1]!.id);

    const outcome = await useEditorStore.getState().openFileFromLink("/a.md", { activate: false });

    expect(outcome).toBe("existing");
    const state = useEditorStore.getState();
    expect(tabPaths()).toEqual(["/a.md", "/b.md", "/c.md"]); // no second tab
    expect(state.activeTabId).toBe(state.tabs[1]!.id); // the focus stays on b
    expect(state.revealedTab).toEqual({ tabId: state.tabs[0]!.id }); // a is revealed
    expect(mockedInvoke).toHaveBeenCalledTimes(3); // no reload of the open note
  });

  test("a new-tab link open focuses an already-open tab without duplicating it, and gives it no opener", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md"); // b is active

    const outcome = await useEditorStore.getState().openFileFromLink("/a.md");

    expect(outcome).toBe("existing");
    const state = useEditorStore.getState();
    expect(tabPaths()).toEqual(["/a.md", "/b.md"]);
    expect(state.activeTabId).toBe(state.tabs[0]!.id);
    expect(state.activeFilePath).toBe("/a.md");
    expect(state.tabs[0]!.opener).toBeUndefined(); // its own history stays its Navigate back
    expect(state.revealedTab).toBeNull();
  });

  test("openFileFromLink dedupes against a pinned tab holding the note", async () => {
    useEditorStore.setState({
      tabs: [{ ...makeFileTab("p", "/a.md"), pinned: true }, makeFileTab("b", "/b.md")],
      activeTabId: "b",
      activeFilePath: "/b.md",
    });

    const background = await useEditorStore
      .getState()
      .openFileFromLink("/a.md", { activate: false });
    expect(background).toBe("existing"); // a pinned tab counts as already open
    expect(tabPaths()).toEqual(["/a.md", "/b.md"]);
    expect(useEditorStore.getState().activeTabId).toBe("b");
    expect(useEditorStore.getState().revealedTab).toEqual({ tabId: "p" });

    const activated = await useEditorStore.getState().openFileFromLink("/a.md");
    expect(activated).toBe("existing");
    expect(useEditorStore.getState().activeTabId).toBe("p");
    expect(tabPaths()).toEqual(["/a.md", "/b.md"]);
  });

  test("openFileFromLink appends at the end when there is no active tab", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });
    useEditorStore.setState({
      tabs: [makeFileTab("z", "/z.md")],
      activeTabId: null,
      activeFilePath: null,
    });

    const outcome = await useEditorStore.getState().openFileFromLink("/a.md", { activate: false });

    expect(outcome).toBe("opened");
    const state = useEditorStore.getState();
    expect(tabPaths()).toEqual(["/z.md", "/a.md"]);
    expect(state.activeTabId).toBeNull();
    expect(state.revealedTab).toEqual({ tabId: state.tabs[1]!.id });
  });

  test("openFileFromLink keeps a fresh tab out of the pinned group", async () => {
    mockedInvoke.mockResolvedValue({ path: "/c.md", content: "c", modified_at: 3 });
    useEditorStore.setState({
      tabs: [{ ...makeFileTab("a", "/a.md"), pinned: true }, makeFileTab("b", "/b.md")],
      activeTabId: "a",
      activeFilePath: "/a.md",
    });

    await useEditorStore.getState().openFileFromLink("/c.md");

    const state = useEditorStore.getState();
    // The pinned tab the link comes from stays first; the new tab takes the first unpinned slot.
    expect(state.tabs.map((tab) => tab.id)).toEqual(["a", expect.any(String), "b"]);
    expect(state.tabs[1]!.location).toEqual({ kind: "file", path: "/c.md" });
    expect(state.tabs[0]!.pinned).toBe(true);
    expect(state.activeTabId).toBe(state.tabs[1]!.id);
    expect(state.tabs[1]!.opener).toBe("a");
  });

  test("navigateToFile over a plugin-view tab opens a link tab right after it", async () => {
    mockedInvoke.mockResolvedValue({ path: "/b.md", content: "b", modified_at: 2 });
    useEditorStore.setState({
      tabs: [
        makeFileTab("a", "/a.md"),
        {
          id: "chat",
          location: { kind: "plugin-view", leafId: "leaf-1", title: "Chat" },
          back: [],
          forward: [],
        },
      ],
      activeTabId: "chat",
      activeFilePath: null,
    });

    const outcome = await useEditorStore.getState().navigateToFile("/b.md");

    expect(outcome).toBe("opened");
    const state = useEditorStore.getState();
    expect(state.tabs.map((tab) => tab.id)).toEqual(["a", "chat", expect.any(String)]);
    expect(state.activeTabId).toBe(state.tabs[2]!.id);
    expect(state.tabs[2]!.location).toEqual({ kind: "file", path: "/b.md" });
    expect(state.revealedTab).toBeNull();
  });

  test("navigateToFile over a plugin-view tab focuses an already-open note instead of duplicating it", async () => {
    useEditorStore.setState({
      tabs: [
        makeFileTab("a", "/a.md"),
        {
          id: "chat",
          location: { kind: "plugin-view", leafId: "leaf-1", title: "Chat" },
          back: [],
          forward: [],
        },
      ],
      activeTabId: "chat",
      activeFilePath: null,
    });

    const outcome = await useEditorStore.getState().navigateToFile("/a.md");

    expect(outcome).toBe("existing");
    const state = useEditorStore.getState();
    expect(state.tabs.map((tab) => tab.id)).toEqual(["a", "chat"]);
    expect(state.activeTabId).toBe("a");
  });

  test("navigateToFile over a pinned active tab opens a link tab after the pinned group", async () => {
    mockedInvoke.mockResolvedValue({ path: "/c.md", content: "c", modified_at: 3 });
    useEditorStore.setState({
      tabs: [{ ...makeFileTab("a", "/a.md"), pinned: true }, makeFileTab("b", "/b.md")],
      activeTabId: "a",
      activeFilePath: "/a.md",
    });

    const outcome = await useEditorStore.getState().navigateToFile("/c.md");

    expect(outcome).toBe("opened");
    const state = useEditorStore.getState();
    expect(state.tabs.map((tab) => tab.id)).toEqual(["a", expect.any(String), "b"]);
    expect(state.tabs[1]!.location).toEqual({ kind: "file", path: "/c.md" });
    expect(state.activeTabId).toBe(state.tabs[1]!.id);
  });

  test("openCompactFile replaces existing tabs with a single file tab", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/c.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");
    await useEditorStore.getState().openCompactFile("/c.md");

    const state = useEditorStore.getState();
    expect(tabPaths()).toEqual(["/c.md"]);
    expect(state.activeFilePath).toBe("/c.md");
    expect(state.openFiles.has("/a.md")).toBe(false);
    expect(state.openFiles.has("/b.md")).toBe(false);
    expect(state.openFiles.get("/c.md")?.content).toBe("c");
  });

  test("removePathReferences closes every tab whose current location matches", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().openFileInNewTab("/b.md");
    await useEditorStore.getState().openFileInNewTab("/a.md");

    expect(tabPaths()).toEqual(["/a.md", "/b.md", "/a.md"]);

    useEditorStore.getState().removePathReferences("/a.md");

    expect(tabPaths()).toEqual(["/b.md"]);
    expect(useEditorStore.getState().openFiles.has("/a.md")).toBe(false);
  });

  test("removePathReferences strips the path from all remaining histories", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/c.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/a.md");
    await useEditorStore.getState().navigateToFile("/b.md");
    await useEditorStore.getState().navigateToFile("/c.md");

    let [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      location: { kind: "file", path: "/c.md" },
      back: [
        { kind: "file", path: "/a.md" },
        { kind: "file", path: "/b.md" },
      ],
    });

    useEditorStore.getState().removePathReferences("/b.md");

    [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      location: { kind: "file", path: "/c.md" },
      back: [{ kind: "file", path: "/a.md" }],
      forward: [],
    });
  });

  test("removePathReferences ensures a launcher tab when the last file tab disappears", async () => {
    mockedInvoke.mockResolvedValue({ path: "/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/a.md");
    useEditorStore.getState().removePathReferences("/a.md");

    const state = useEditorStore.getState();
    expect(state.tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
    expect(state.activeFilePath).toBeNull();
    expect(state.openFiles.size).toBe(0);
  });

  test("removePathsWithPrefix closes all tabs whose path starts with prefix", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/ws/dir/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/ws/dir/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/ws/other.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/ws/dir/a.md");
    await useEditorStore.getState().openFileInNewTab("/ws/dir/b.md");
    await useEditorStore.getState().openFileInNewTab("/ws/other.md");

    expect(tabPaths()).toEqual(["/ws/dir/a.md", "/ws/dir/b.md", "/ws/other.md"]);

    useEditorStore.getState().removePathsWithPrefix("/ws/dir");

    expect(tabPaths()).toEqual(["/ws/other.md"]);
    expect(useEditorStore.getState().openFiles.has("/ws/dir/a.md")).toBe(false);
    expect(useEditorStore.getState().openFiles.has("/ws/dir/b.md")).toBe(false);
    expect(useEditorStore.getState().openFiles.has("/ws/other.md")).toBe(true);
  });

  test("removePathsWithPrefix strips matching paths from remaining histories", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/ws/dir/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/ws/dir/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/ws/other.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/ws/dir/a.md");
    await useEditorStore.getState().navigateToFile("/ws/dir/b.md");
    await useEditorStore.getState().navigateToFile("/ws/other.md");

    // Tab has back history: [/ws/dir/a.md, /ws/dir/b.md]
    useEditorStore.getState().removePathsWithPrefix("/ws/dir");

    const [tab] = useEditorStore.getState().tabs;
    expect(tab).toMatchObject({
      location: { kind: "file", path: "/ws/other.md" },
      back: [],
    });
  });

  test("removePathsWithPrefix does not match sibling prefixes", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/ws/notes/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({
        path: "/ws/notes-archive/b.md",
        content: "b",
        modified_at: 2,
      });

    await useEditorStore.getState().openFile("/ws/notes/a.md");
    await useEditorStore.getState().openFileInNewTab("/ws/notes-archive/b.md");

    useEditorStore.getState().removePathsWithPrefix("/ws/notes");

    expect(tabPaths()).toEqual(["/ws/notes-archive/b.md"]);
  });

  test("removePathsWithPrefix ensures launcher tab when all tabs removed", async () => {
    mockedInvoke.mockResolvedValue({ path: "/ws/dir/a.md", content: "a", modified_at: 1 });

    await useEditorStore.getState().openFile("/ws/dir/a.md");
    useEditorStore.getState().removePathsWithPrefix("/ws/dir");

    const state = useEditorStore.getState();
    expect(state.tabs).toEqual([
      { id: expect.any(String), location: { kind: "launcher" }, back: [], forward: [] },
    ]);
  });

  test("rewritePathPrefix rewrites location, history, and openFiles keys", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/ws/old/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({ path: "/ws/old/b.md", content: "b", modified_at: 2 })
      .mockResolvedValueOnce({ path: "/ws/other.md", content: "c", modified_at: 3 });

    await useEditorStore.getState().openFile("/ws/old/a.md");
    await useEditorStore.getState().navigateToFile("/ws/old/b.md");

    // Open a second tab for an unrelated file
    await useEditorStore.getState().openFileInNewTab("/ws/other.md");

    useEditorStore.getState().rewritePathPrefix("/ws/old", "/ws/new");

    const state = useEditorStore.getState();
    const fileTabs = state.tabs.filter((t) => t.location.kind === "file");

    // First tab should have rewritten paths
    expect(fileTabs[0]).toMatchObject({
      location: { kind: "file", path: "/ws/new/b.md" },
      back: [{ kind: "file", path: "/ws/new/a.md" }],
    });

    // Second tab is unchanged
    expect(fileTabs[1]).toMatchObject({
      location: { kind: "file", path: "/ws/other.md" },
    });

    // openFiles keys should be rewritten
    expect(state.openFiles.has("/ws/new/a.md")).toBe(true);
    expect(state.openFiles.has("/ws/new/b.md")).toBe(true);
    expect(state.openFiles.has("/ws/old/a.md")).toBe(false);
    expect(state.openFiles.has("/ws/old/b.md")).toBe(false);

    // Rewritten files should have updated path field
    expect(state.openFiles.get("/ws/new/a.md")?.path).toBe("/ws/new/a.md");
  });

  test("rewritePathPrefix does not match sibling prefixes", async () => {
    mockedInvoke
      .mockResolvedValueOnce({ path: "/ws/notes/a.md", content: "a", modified_at: 1 })
      .mockResolvedValueOnce({
        path: "/ws/notes-archive/b.md",
        content: "b",
        modified_at: 2,
      });

    await useEditorStore.getState().openFile("/ws/notes/a.md");
    await useEditorStore.getState().openFileInNewTab("/ws/notes-archive/b.md");

    useEditorStore.getState().rewritePathPrefix("/ws/notes", "/ws/renamed");

    expect(tabPaths()).toEqual(["/ws/renamed/a.md", "/ws/notes-archive/b.md"]);
  });
});

describe("workspace-store rewriteExpandedDir", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useWorkspaceStore.setState({
      root: "/ws",
      directoryCache: new Map([
        ["/ws", []],
        ["/ws/dir", []],
        ["/ws/dir/sub", []],
      ]),
      expandedDirs: new Set(["/ws/dir", "/ws/dir/sub"]),
    });
  });

  test("rewrites the folder and its expanded children", () => {
    useWorkspaceStore.getState().rewriteExpandedDir("/ws/dir", "/ws/renamed");

    const expanded = useWorkspaceStore.getState().expandedDirs;
    expect(expanded.has("/ws/dir")).toBe(false);
    expect(expanded.has("/ws/dir/sub")).toBe(false);
    expect(expanded.has("/ws/renamed")).toBe(true);
    expect(expanded.has("/ws/renamed/sub")).toBe(true);
  });

  test("rekeys directory cache entries", () => {
    useWorkspaceStore.getState().rewriteExpandedDir("/ws/dir", "/ws/renamed");

    const cache = useWorkspaceStore.getState().directoryCache;
    expect(cache.has("/ws/dir")).toBe(false);
    expect(cache.has("/ws/dir/sub")).toBe(false);
    expect(cache.has("/ws/renamed")).toBe(true);
    expect(cache.has("/ws/renamed/sub")).toBe(true);
    // Root entry should be unchanged
    expect(cache.has("/ws")).toBe(true);
  });

  test("is a no-op when the folder is not expanded", () => {
    useWorkspaceStore.setState({
      expandedDirs: new Set(["/ws/other"]),
    });

    useWorkspaceStore.getState().rewriteExpandedDir("/ws/dir", "/ws/renamed");

    expect(useWorkspaceStore.getState().expandedDirs.has("/ws/other")).toBe(true);
    expect(useWorkspaceStore.getState().expandedDirs.size).toBe(1);
  });
});

describe("ui-store", () => {
  beforeEach(() => {
    useUIStore.setState({
      isCommandPaletteOpen: false,
      commandPaletteIntent: "search",
      commandPaletteSearch: "",
    });

    useSettingsStore.setState({
      settings: {
        "appearance.sidebar-visible": true,
        "appearance.theme": "system",
      },
      isLoaded: true,
    });
  });

  test("toggleSidebar toggles collapsed state", () => {
    mockedInvoke.mockResolvedValue(undefined);

    toggleSidebar();
    expect(useSettingsStore.getState().settings["appearance.sidebar-visible"]).toBe(false);

    toggleSidebar();
    expect(useSettingsStore.getState().settings["appearance.sidebar-visible"]).toBe(true);
  });

  test("openCommandPalette and closeCommandPalette", () => {
    useUIStore.getState().openCommandPalette();
    expect(useUIStore.getState().isCommandPaletteOpen).toBe(true);
    expect(useUIStore.getState().commandPaletteIntent).toBe("search");

    useUIStore.getState().openCommandPalette("create-file");
    expect(useUIStore.getState().commandPaletteIntent).toBe("create-file");

    useUIStore.getState().closeCommandPalette();
    expect(useUIStore.getState().isCommandPaletteOpen).toBe(false);
    expect(useUIStore.getState().commandPaletteIntent).toBe("search");
  });

  test("closeCommandPalette resets commandPaletteSearch", () => {
    useUIStore.getState().setCommandPaletteSearch("hello");
    expect(useUIStore.getState().commandPaletteSearch).toBe("hello");

    useUIStore.getState().closeCommandPalette();
    expect(useUIStore.getState().commandPaletteSearch).toBe("");
  });

  test("toggleTheme cycles system→light→dark→system", () => {
    mockedInvoke.mockResolvedValue(undefined);

    toggleTheme();
    expect(useSettingsStore.getState().settings["appearance.theme"]).toBe("light");

    toggleTheme();
    expect(useSettingsStore.getState().settings["appearance.theme"]).toBe("dark");

    toggleTheme();
    expect(useSettingsStore.getState().settings["appearance.theme"]).toBe("system");
  });
});

describe("workspace-store removeRecentWorkspace", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useWorkspaceStore.setState({
      root: null,
      chromeMode: "workspace",
      directoryCache: new Map(),
      expandedDirs: new Set(),
      recentWorkspaces: ["/a", "/b", "/c"],
    });
  });

  test("removeRecentWorkspace removes entry", async () => {
    mockedInvoke.mockResolvedValue(undefined);
    await useWorkspaceStore.getState().removeRecentWorkspace("/b");
    expect(useWorkspaceStore.getState().recentWorkspaces).toEqual(["/a", "/c"]);
  });
});

describe("workspace-store isStartupResolved", () => {
  beforeEach(() => {
    useWorkspaceStore.setState({ isStartupResolved: false });
  });

  test("isStartupResolved starts as false", () => {
    expect(useWorkspaceStore.getState().isStartupResolved).toBe(false);
  });

  test("setStartupResolved sets it to true", () => {
    useWorkspaceStore.getState().setStartupResolved();
    expect(useWorkspaceStore.getState().isStartupResolved).toBe(true);
  });
});

describe("workspace-store restoreFromBundle", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useWorkspaceStore.setState({
      root: null,
      chromeMode: "workspace",
      directoryCache: new Map(),
      expandedDirs: new Set(),
      pinnedFiles: [],
      sidebarMetadataVersion: 0,
      recentWorkspaces: [],
      fileCount: 0,
    });
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [],
      activeTabId: null,
      activeFilePath: null,
    });
  });

  test("workspace+file restore stays in workspace chrome and opens the file as a tab", async () => {
    mockedInvoke.mockResolvedValue({ path: "/ws/a.md", content: "a", modified_at: 1 });

    await useWorkspaceStore.getState().restoreFromBundle({
      workspace: { root: "/ws", name: "ws", file_count: 1, epoch: 1 },
      entries: [],
      recent_workspaces: ["/ws"],
      session: null,
      active_file: null,
      open_file: "/ws/a.md",
    });

    expect(useWorkspaceStore.getState().chromeMode).toBe("workspace");
    expect(useWorkspaceStore.getState().root).toBe("/ws");
    await vi.waitFor(() => {
      expect(tabPaths()).toEqual(["/ws/a.md"]);
    });
  });
});

describe("handleOpenPayload", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useWorkspaceStore.setState({
      root: "/ws",
      chromeMode: "workspace",
      directoryCache: new Map(),
      expandedDirs: new Set(),
      pinnedFiles: [],
      sidebarMetadataVersion: 0,
      recentWorkspaces: [],
      fileCount: 0,
    });
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [],
      activeTabId: null,
      activeFilePath: null,
    });
  });

  test("same-workspace file payload keeps normal workspace chrome", async () => {
    mockedInvoke.mockResolvedValue({ path: "/ws/a.md", content: "a", modified_at: 1 });

    await handleOpenPayload({ workspace: "/ws", file: "/ws/a.md" });

    expect(useWorkspaceStore.getState().chromeMode).toBe("workspace");
    expect(tabPaths()).toEqual(["/ws/a.md"]);
  });

  test("file-only payload on a workspace window opens a standalone window", async () => {
    mockedInvoke.mockResolvedValue(undefined);

    await handleOpenPayload({ workspace: null, file: "/anywhere/note.md" });

    expect(mockedInvoke).toHaveBeenCalledWith("open_file_in_standalone_window", {
      path: "/anywhere/note.md",
    });
    expect(useWorkspaceStore.getState().chromeMode).toBe("workspace");
    expect(tabPaths()).toEqual([]);
  });

  test("file-only payload on a rootless window enters compact mode and watches the file", async () => {
    mockedInvoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "read_file"
          ? { path: "/anywhere/note.md", content: "n", modified_at: 1 }
          : undefined,
      ),
    );
    useWorkspaceStore.setState({ root: null });

    await handleOpenPayload({ workspace: null, file: "/anywhere/note.md" });

    expect(useWorkspaceStore.getState().chromeMode).toBe("compact-file");
    expect(tabPaths()).toEqual(["/anywhere/note.md"]);
    expect(mockedInvoke).toHaveBeenCalledWith("watch_standalone_file", {
      path: "/anywhere/note.md",
    });
  });

  test("navigating to a linked file in a compact window re-points the watcher", async () => {
    mockedInvoke.mockImplementation((command, args) =>
      Promise.resolve(
        command === "read_file"
          ? { path: (args as { path?: string })?.path, content: "n", modified_at: 1 }
          : undefined,
      ),
    );
    useWorkspaceStore.setState({ root: null });

    // Open the first standalone file, then follow an internal link to another.
    await handleOpenPayload({ workspace: null, file: "/anywhere/a.md" });
    await useEditorStore.getState().navigateToFile("/anywhere/b.md");

    expect(useWorkspaceStore.getState().chromeMode).toBe("compact-file");
    expect(tabPaths()).toEqual(["/anywhere/b.md"]);
    expect(mockedInvoke).toHaveBeenCalledWith("watch_standalone_file", {
      path: "/anywhere/b.md",
    });
  });

  test("folder payload on a standalone compact window opens a new workspace window", async () => {
    mockedInvoke.mockResolvedValue(undefined);
    useWorkspaceStore.setState({ root: null, chromeMode: "compact-file" });

    await handleOpenPayload({ workspace: "/other", file: null });

    expect(mockedInvoke).toHaveBeenCalledWith("open_workspace_in_new_window", {
      path: "/other",
      file: null,
    });
    expect(useWorkspaceStore.getState().chromeMode).toBe("compact-file");
    expect(useWorkspaceStore.getState().root).toBeNull();
  });

  test("different workspace payload delegates to a new window", async () => {
    mockedInvoke.mockResolvedValue(undefined);

    await handleOpenPayload({ workspace: "/other", file: "/other/a.md" });

    expect(mockedInvoke).toHaveBeenCalledWith("open_workspace_in_new_window", {
      path: "/other",
      file: "/other/a.md",
    });
    expect(useWorkspaceStore.getState().root).toBe("/ws");
  });
});

describe("createPendingOpenDrainer", () => {
  test("drains queued payloads in order", async () => {
    const queue = [
      { workspace: "/a", file: null },
      { workspace: "/b", file: "/b/note.md" },
    ];
    const handled: Array<{ workspace: string | null; file: string | null }> = [];
    const drainPendingOpens = createPendingOpenDrainer(
      async () => queue.shift() ?? null,
      async (payload) => {
        handled.push(payload);
      },
    );

    await drainPendingOpens();

    expect(handled).toEqual([
      { workspace: "/a", file: null },
      { workspace: "/b", file: "/b/note.md" },
    ]);
  });

  test("re-runs when another drain is requested mid-flight", async () => {
    type TestPayload = { workspace: string; file: null };

    const queue = [{ workspace: "/a", file: null }];
    const handled: string[] = [];
    let nextPollStarted: (() => void) | null = null;
    let blockOnEmpty = true;
    const nextPollResponse = createDeferred<TestPayload | null>();

    const takePendingOpen = vi.fn(async () => {
      if (queue.length > 0) {
        return queue.shift() ?? null;
      }

      if (!blockOnEmpty) {
        return null;
      }

      blockOnEmpty = false;

      nextPollStarted?.();

      return await nextPollResponse.promise;
    });

    const nextPoll = new Promise<void>((resolve) => {
      nextPollStarted = resolve;
    });

    let drainPendingOpens!: () => Promise<void>;
    drainPendingOpens = createPendingOpenDrainer(takePendingOpen, async (payload) => {
      handled.push(payload.workspace!);
    });

    const firstDrain = drainPendingOpens();
    await nextPoll;

    queue.push({ workspace: "/b", file: null });
    const secondDrain = drainPendingOpens();
    nextPollResponse.resolve(null);

    await firstDrain;
    await secondDrain;

    expect(handled).toEqual(["/a", "/b"]);
    expect(takePendingOpen).toHaveBeenCalledTimes(4);
  });

  test("continues draining after a failed payload", async () => {
    const queue = [
      { workspace: "/broken", file: null },
      { workspace: "/ok", file: null },
    ];
    const handled: string[] = [];
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    const drainPendingOpens = createPendingOpenDrainer(
      async () => queue.shift() ?? null,
      async (payload) => {
        if (payload.workspace === "/broken") {
          throw new Error("boom");
        }
        handled.push(payload.workspace!);
      },
    );

    await drainPendingOpens();

    expect(handled).toEqual(["/ok"]);
    expect(consoleError).toHaveBeenCalled();
    consoleError.mockRestore();
  });
});

describe("workspace-store closeWorkspace", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockedInvoke.mockResolvedValue(undefined);
    useWorkspaceStore.setState({
      root: "/test",
      chromeMode: "workspace",
      isIndexing: true,
      directoryCache: new Map([["/test", []]]),
      expandedDirs: new Set(["/test/dir"]),
      recentWorkspaces: ["/test"],
    });
    useEditorStore.setState({
      openFiles: new Map([
        [
          "/test/a.md",
          {
            path: "/test/a.md",
            frontmatter: null,
            content: "a",
            title: "",
            titleSource: "none",
            diskContent: "a",
            isDirty: false,
            isLoading: false,
            saveError: null,
            reloadVersion: 0,
            scrollPos: 0,
            cursorPos: 0,
            selections: [],
            displayDate: null,
            stats: { words: 0, characters: 0, paragraphs: 0 },
          },
        ],
      ]),
      tabs: [makeFileTab("tab-a", "/test/a.md")],
      activeTabId: "tab-a",
      activeFilePath: "/test/a.md",
    });
  });

  test("closeWorkspace invalidates the backend before resetting workspace and editor state", async () => {
    const close = createDeferred<unknown>();
    mockedInvoke.mockImplementation((command: string) =>
      command === "close_workspace" ? close.promise : Promise.resolve(null),
    );
    const closing = useWorkspaceStore.getState().closeWorkspace();

    // the before-window-close flush runs first, then the backend is told
    await vi.waitFor(() =>
      expect(mockedInvoke).toHaveBeenCalledWith("close_workspace", { root: "/test" }),
    );
    expect(useWorkspaceStore.getState().root).toBe("/test");

    close.resolve(null);
    await closing;

    const ws = useWorkspaceStore.getState();
    expect(ws.root).toBeNull();
    expect(ws.directoryCache.size).toBe(0);
    expect(ws.expandedDirs.size).toBe(0);
    expect(ws.isIndexing).toBe(false);

    const ed = useEditorStore.getState();
    expect(ed.openFiles.size).toBe(0);
    expect(ed.activeFilePath).toBeNull();
    expect(ed.tabs).toEqual([]);
  });

  test("closeWorkspace is no-op when no workspace is open", async () => {
    useWorkspaceStore.setState({ root: null });
    await useWorkspaceStore.getState().closeWorkspace();
    expect(useWorkspaceStore.getState().root).toBeNull();
    expect(mockedInvoke).not.toHaveBeenCalledWith("close_workspace", expect.anything());
  });
});

describe("title never leaks across navigation or tab reuse", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [],
      activeTabId: null,
      activeFilePath: null,
    });
    useWorkspaceStore.setState({ chromeMode: "workspace" });
  });

  test("navigating from a folder note (# Overview) to a sub note keeps each file's own title", async () => {
    mockedInvoke
      .mockResolvedValueOnce({
        path: "/v/Daniel/Daniel.md",
        content: "# Overview\n\nSummary",
        modified_at: 1,
      })
      .mockResolvedValueOnce({
        path: "/v/Daniel/Notes/2026-08-31 - Spec.md",
        content: "---\ntags: [employee-note]\n---\n# Description\n\nBody",
        modified_at: 2,
      });
    const folderNote = "/v/Daniel/Daniel.md";
    const subNote = "/v/Daniel/Notes/2026-08-31 - Spec.md";

    await useEditorStore.getState().openFile(folderNote);
    await useEditorStore.getState().navigateToFile(subNote);

    const { tabs, openFiles } = useEditorStore.getState();
    expect(tabs[0].location).toMatchObject({ kind: "file", path: subNote });
    // The store carries no title for either note: both render their file name.
    expect(openFiles.get(folderNote)?.title).toBe("");
    expect(openFiles.get(subNote)?.title).toBe("");
    for (const p of [folderNote, subNote]) {
      expect(noteLabel(p, openFiles.get(p)?.title).text).toBe(
        p.slice(p.lastIndexOf("/") + 1).replace(/\.md$/, ""),
      );
    }
    // Editing the sub note's heading, or the folder note's, changes neither label.
    useEditorStore.getState().updateContent(subNote, "# Overview\n\nBody");
    expect(useEditorStore.getState().openFiles.get(subNote)?.title).toBe("");
  });

  test("an override stays with its own file when the tab navigates away and back", async () => {
    mockedInvoke
      .mockResolvedValueOnce({
        path: "/v/A.md",
        content: "---\ntitle: Pretty A\n---\n# H\n",
        modified_at: 1,
      })
      .mockResolvedValueOnce({ path: "/v/B.md", content: "# H\n", modified_at: 2 });
    await useEditorStore.getState().openFile("/v/A.md");
    await useEditorStore.getState().navigateToFile("/v/B.md");
    const { openFiles } = useEditorStore.getState();
    expect(noteLabel("/v/B.md", openFiles.get("/v/B.md")?.title).text).toBe("B");
    expect(noteLabel("/v/A.md", openFiles.get("/v/A.md")?.title).text).toBe("Pretty A");
  });
});

// Navigate back on a tab a link opened returns to the tab the link was in (the maintainer's rule,
// 2026-12-15; SPECs/link-activation-spec.md). Forward undoes that jump.
describe("link opener: Navigate back and forward", () => {
  const store = () => useEditorStore.getState();
  const active = () => store().activeTabId;
  const tab = (id: string) => store().tabs.find((t) => t.id === id)!;
  const canBack = () => canNavigateBack(store().tabs, tab(active()!));
  const canForward = () => canNavigateForward(store().tabs, tab(active()!));

  beforeEach(async () => {
    vi.clearAllMocks();
    mockedInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd !== "read_file") return undefined;
      const path = (args as { path: string }).path;
      return { path, content: path, modified_at: 1 };
    });
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [makeFileTab("src", "/src.md"), makeFileTab("other", "/other.md")],
      closedTabs: [],
      activeTabId: "src",
      activeFilePath: "/src.md",
      revealedTab: null,
    });
    await store().openFileFromLink("/new.md");
  });

  const newTabId = () => store().tabs[1]!.id;

  test("a link open that fails to load hands the focus back to the source tab, not a neighbour", async () => {
    store().setActiveTab("src");
    mockedInvoke.mockRejectedValueOnce(new Error("read failed"));

    await expect(store().openFileFromLink("/missing.md")).rejects.toThrow();

    expect(active()).toBe("src");
    expect(tabPaths()).toEqual(["/src.md", "/new.md", "/other.md"]);
  });

  test("the plugin API's background open records no opener (the user never left the tab)", async () => {
    store().setActiveTab("src");
    await store().openFileFromLink("/bg.md", { activate: false });

    expect(active()).toBe("src");
    expect(
      store().tabs.find((t) => t.location.kind === "file" && t.location.path === "/bg.md")!.opener,
    ).toBeUndefined();
  });

  test("back on a fresh link-opened tab activates the opener and keeps the new tab", async () => {
    expect(active()).toBe(newTabId());
    expect(canBack()).toBe(true);

    await store().navigateBack();

    expect(active()).toBe("src");
    expect(store().activeFilePath).toBe("/src.md");
    expect(tabPaths()).toEqual(["/src.md", "/new.md", "/other.md"]); // the new tab stays open
    expect(store().tabs[1]!.opener).toBe("src"); // and keeps its opener
  });

  test("back uses the tab's own history first, then the opener", async () => {
    const id = newTabId();
    await store().navigateToFile("/deeper.md");
    await store().navigateBack();
    expect(active()).toBe(id);
    expect(store().activeFilePath).toBe("/new.md");
    await store().navigateBack();
    expect(active()).toBe("src");
  });

  test("an opener that was closed: back does nothing and is disabled", async () => {
    const id = newTabId();
    store().closeTab("src");
    store().setActiveTab(id);
    expect(canBack()).toBe(false);

    await store().navigateBack();

    expect(active()).toBe(id);
    expect(store().activeFilePath).toBe("/new.md");
  });

  test("forward on the opener returns to the tab it came back from, once", async () => {
    const id = newTabId();
    await store().navigateBack();
    expect(canForward()).toBe(true);

    await store().navigateForward();
    expect(active()).toBe(id);

    store().setActiveTab("src");
    expect(canForward()).toBe(false); // used up
  });

  test("forward to the link-opened tab is gone once the opener navigates", async () => {
    await store().navigateBack();
    await store().navigateToFile("/elsewhere.md");
    await store().navigateBack(); // its own history: back to /src.md, forward is /elsewhere.md
    expect(active()).toBe("src");

    await store().navigateForward();

    expect(active()).toBe("src");
    expect(store().activeFilePath).toBe("/elsewhere.md");
  });

  test("forward to a link-opened tab that was closed does nothing", async () => {
    const id = newTabId();
    await store().navigateBack();
    store().closeTab(id);
    expect(canForward()).toBe(false);

    await store().navigateForward();

    expect(active()).toBe("src");
  });

  test("the opener is saved with the session as an index and restored to the new ids", async () => {
    const snapshot = getEditorSessionSnapshot(store());
    expect(snapshot.tabs.map((t) => t.opener)).toEqual([undefined, 0, undefined]);

    await store().restoreSession(snapshot.tabs, snapshot.activeIndex);

    const [src, opened] = store().tabs;
    expect(opened!.opener).toBe(src!.id);
    expect(src!.id).not.toBe("src"); // fresh ids, the relation follows them
  });
});

// The maintainer's answers of 2026-12-15 (A: an already-open note, B: closing, C: every new tab)
// and the review's fixes (launcher replacement, focus marks, the gesture source).
describe("new tabs and focus marks", () => {
  const store = () => useEditorStore.getState();
  const active = () => store().activeTabId;
  const tab = (id: string) => store().tabs.find((t) => t.id === id)!;
  const byPath = (path: string) =>
    store().tabs.find((t) => t.location.kind === "file" && t.location.path === path)!;
  const canBack = () => canNavigateBack(store().tabs, tab(active()!));
  const canForward = () => canNavigateForward(store().tabs, tab(active()!));

  beforeEach(() => {
    vi.clearAllMocks();
    mockedInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd !== "read_file") return undefined;
      const path = (args as { path: string }).path;
      return { path, content: path, modified_at: 1 };
    });
    const withHistory = { ...makeFileTab("old", "/old.md"), back: [locationForPathOf("/prev.md")] };
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [makeFileTab("src", "/src.md"), makeFileTab("other", "/other.md"), withHistory],
      closedTabs: [],
      activeTabId: "src",
      activeFilePath: "/src.md",
      revealedTab: null,
    });
  });

  test("A: a link to an open note focuses it; Navigate back returns to the source first, once", async () => {
    await store().openFileFromLink("/old.md");
    expect(active()).toBe("old");
    expect(canBack()).toBe(true);

    await store().navigateBack();
    expect(active()).toBe("src");
    expect(tab("old").back).toHaveLength(1); // its own history is still there
    expect(tab("old").opener).toBeUndefined(); // no permanent opener for a tab it did not create

    await store().navigateForward();
    expect(active()).toBe("old");
    await store().navigateBack(); // forward set the mark again
    expect(active()).toBe("src");
    store().setActiveTab("old");
    await store().navigateBack(); // the mark went when the focus left: its own history now
    expect(active()).toBe("old");
    expect(store().activeFilePath).toBe("/prev.md");
  });

  test("A: the back mark is dropped when the focused tab navigates", async () => {
    await store().openFileFromLink("/old.md");
    await store().navigateToFile("/elsewhere.md");
    await store().navigateBack();
    expect(active()).toBe("old");
    expect(store().activeFilePath).toBe("/old.md");
  });

  test("B: closing a link-opened tab focuses the tab the link was in", async () => {
    await store().openFileFromLink("/new.md");
    const opened = active()!;
    store().closeTabByUser(opened);
    expect(active()).toBe("src");
  });

  test("B: after a switch away and back, closing it focuses a neighbour as before", async () => {
    await store().openFileFromLink("/new.md");
    const opened = active()!;
    store().setActiveTab("other");
    store().setActiveTab(opened);
    store().closeTabByUser(opened);
    expect(active()).toBe("other"); // the neighbour to the right
  });

  test("F1: closing a link-opened tab after navigating inside it still returns to the source", async () => {
    await store().openFileFromLink("/new.md");
    await store().navigateToFile("/deeper.md");
    store().closeActiveTab();
    expect(active()).toBe("src");
  });

  test("F1: the same for an already-open tab the link focused", async () => {
    await store().openFileFromLink("/old.md");
    await store().navigateToFile("/deeper.md");
    store().closeActiveTab();
    expect(active()).toBe("src");
  });

  test("B: closing a focused already-open tab returns to the source too", async () => {
    await store().openFileFromLink("/old.md");
    store().closeTabByUser("old");
    expect(active()).toBe("src");
  });

  test("C: Open in new tab never dedupes, and places like a link", async () => {
    await store().openFileInNewTab("/src.md");
    expect(
      store()
        .tabs.map((t) => t.id)
        .slice(0, 1),
    ).toEqual(["src"]);
    expect(tabPaths()).toEqual(["/src.md", "/src.md", "/other.md", "/old.md"]);
    expect(tab(active()!).opener).toBe("src");
    await store().navigateBack();
    expect(active()).toBe("src");
  });

  test("2: a new-tab gesture from the new-tab page replaces it, with no opener", async () => {
    useEditorStore.setState({
      tabs: [
        makeFileTab("a", "/a.md"),
        { id: "l", location: { kind: "launcher" }, back: [], forward: [] },
      ],
      activeTabId: "l",
      activeFilePath: null,
    });
    await store().openFileFromLink("/n.md");
    expect(store().tabs.map((t) => t.id)).toEqual(["a", "l"]);
    expect(tab("l").location).toEqual({ kind: "file", path: "/n.md" });
    expect(tab("l").opener).toBeUndefined();
    expect(active()).toBe("l");
  });

  test("3: forward after a tab switch does nothing (the mark went with the focus)", async () => {
    await store().openFileFromLink("/new.md");
    await store().navigateBack();
    expect(canForward()).toBe(true);
    store().setActiveTab("other");
    store().setActiveTab("src");
    expect(canForward()).toBe(false);
  });

  test("3: a reopened closed tab comes back without focus marks", async () => {
    await store().openFileFromLink("/old.md");
    store().closeTab("old");
    await store().reopenClosedTab();
    const reopened = byPath("/old.md");
    expect(reopened.cameFrom).toBeUndefined();
    expect(reopened.returnTo).toBeUndefined();
  });

  test("4: an open whose source lost the focus meanwhile goes next to it and only reveals", async () => {
    store().setActiveTab("other");
    await store().openFileFromLink("/late.md", { from: "src" });
    expect(tabPaths()).toEqual(["/src.md", "/late.md", "/other.md", "/old.md"]);
    expect(active()).toBe("other"); // no focus stolen
    expect(store().revealedTab).toEqual({ tabId: byPath("/late.md").id });
    expect(byPath("/late.md").opener).toBe("src");
  });

  test("4: a source that was closed meanwhile falls back to the active tab", async () => {
    store().setActiveTab("other");
    store().closeTab("src");
    await store().openFileFromLink("/late.md", { from: "src" });
    expect(active()).toBe(byPath("/late.md").id);
    expect(byPath("/late.md").opener).toBe("other");
  });

  test.each([
    ["a link in the current tab", () => store().navigateToFile("/a.md")],
    ["an open from the sidebar", () => store().openFile("/a.md")],
  ])("A: %s to a pinned note focuses it; Navigate back returns", async (_name, open) => {
    useEditorStore.setState({
      tabs: [
        { ...makeFileTab("a", "/a.md"), pinned: true },
        { ...makeFileTab("b", "/b.md"), pinned: true },
      ],
      activeTabId: "b",
      activeFilePath: "/b.md",
    });
    await open();
    expect(active()).toBe("a");
    expect(canBack()).toBe(true);
    await store().navigateBack();
    expect(active()).toBe("b");
  });

  test("a pinned source keeps the new tab out of the pinned group", async () => {
    useEditorStore.setState({
      tabs: [{ ...makeFileTab("p", "/p.md"), pinned: true }, makeFileTab("u", "/u.md")],
      activeTabId: "p",
      activeFilePath: "/p.md",
    });
    await store().openFileFromLink("/n.md");
    expect(store().tabs.map((t) => t.id)).toEqual(["p", active(), "u"]);
    expect(tab(active()!).opener).toBe("p");
  });

  test.each([
    [
      "an unknown location kind before the opener",
      [{ location: { kind: "nope" }, back: [], forward: [] }, src(), opened(1)],
      0, // saved index 1, restored first once the unknown tab is dropped
    ],
    ["an index past the end", [src(), opened(99)], null],
    ["its own index", [src(), opened(1)], null],
    ["a pinned opener after the tab", [opened(1), { ...src(), pinned: true }], 0],
  ] as const)("session restore with %s", async (_name, tabs, openerAt) => {
    await store().restoreSession(tabs as never, 0);
    const restored = byPath("/n.md");
    const expected = openerAt === null ? undefined : byPath("/s.md").id;
    expect(restored.opener).toBe(expected);
    if (openerAt !== null) expect(store().tabs.findIndex((t) => t.id === expected)).toBe(openerAt);
  });

  // A read that fails late undoes only its own open, never what the user did meanwhile.
  describe("a failed load", () => {
    let failSlow: () => void = () => {};
    beforeEach(() => {
      mockedInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
        if (cmd !== "read_file") return undefined;
        const path = (args as { path: string }).path;
        if (path === "/missing.md") throw new Error("read failed");
        if (path === "/slow.md") {
          return new Promise((_resolve, reject) => {
            failSlow = () => reject(new Error("read failed"));
          });
        }
        return { path, content: path, modified_at: 1 };
      });
    });

    test("from the new-tab page brings the new-tab page back in its place", async () => {
      useEditorStore.setState({
        tabs: [
          makeFileTab("a", "/a.md"),
          { id: "l", location: { kind: "launcher" }, back: [], forward: [] },
          makeFileTab("b", "/b.md"),
        ],
        activeTabId: "l",
        activeFilePath: null,
      });
      await expect(store().openFileFromLink("/missing.md")).rejects.toThrow();
      expect(store().tabs.map((t) => t.id)).toEqual(["a", "l", "b"]);
      expect(tab("l").location).toEqual({ kind: "launcher" });
      expect(active()).toBe("l");
      expect(store().activeFilePath).toBeNull();
    });

    test("of a new tab the user navigated meanwhile leaves the newer note open", async () => {
      const open = store().openFileFromLink("/slow.md");
      const opened = active()!;
      await store().navigateToFile("/y.md");
      failSlow();
      await expect(open).rejects.toThrow();
      expect(tab(opened).location).toEqual({ kind: "file", path: "/y.md" });
      expect(active()).toBe(opened);
    });

    test.each([
      ["a navigation", () => store().navigateToFile("/slow.md")],
      ["a Navigate back", () => store().navigateBack()],
      ["a Navigate forward", () => store().navigateForward()],
    ])("of %s after the focus left does not bring back the tab's marks", async (_n, go) => {
      // "old" was focused by a link from "src" and closing it would return there; its own
      // history leads to the slow note both ways.
      const slow = locationForPathOf("/slow.md");
      useEditorStore.setState({
        tabs: store().tabs.map((t) =>
          t.id === "old" ? { ...t, back: [slow], forward: [slow], closeTo: "src" } : t,
        ),
        activeTabId: "old",
        activeFilePath: "/old.md",
      });
      const pending = go();
      store().setActiveTab("other"); // the marks go with the focus
      failSlow();
      await pending;
      expect(tab("old").location).toEqual({ kind: "file", path: "/old.md" });
      expect(tab("old").closeTo).toBeUndefined();
      store().setActiveTab("old");
      store().closeTabByUser("old");
      expect(active()).toBe("other"); // a neighbour, not the expired close target
    });
  });
});

describe("tabs a plugin opens by itself (not a gesture)", () => {
  test("a plugin-created main tab is appended at the end, shown, with no opener and no marks", () => {
    useEditorStore.setState({
      openFiles: new Map(),
      tabs: [makeFileTab("a", "/a.md"), makeFileTab("b", "/b.md")],
      closedTabs: [],
      activeTabId: "a",
      activeFilePath: "/a.md",
      revealedTab: null,
    });
    openPluginViewTab({ leafId: "leaf-1", title: "Kanban" }, { plugin: "main-tab" });
    const state = useEditorStore.getState();
    const made = state.tabs.at(-1)!;
    expect(state.tabs.map((t) => t.id).slice(0, 2)).toEqual(["a", "b"]);
    expect(made.location).toEqual({ kind: "plugin-view", leafId: "leaf-1", title: "Kanban" });
    expect(state.activeTabId).toBe(made.id);
    expect(made.opener).toBeUndefined();
    expect(made.cameFrom).toBeUndefined();
    expect(made.closeTo).toBeUndefined();
  });

  test("a user's openOrFocus (Settings) keeps the new placement", () => {
    useEditorStore.setState({
      tabs: [makeFileTab("a", "/a.md"), makeFileTab("b", "/b.md")],
      activeTabId: "a",
      activeFilePath: "/a.md",
    });
    openSettings();
    const state = useEditorStore.getState();
    expect(state.tabs[1]!.location.kind).toBe("settings");
    expect(state.tabs[1]!.opener).toBe("a");
  });
});

function src() {
  return { location: { kind: "file", path: "/s.md" }, back: [], forward: [] };
}
function opened(opener: number) {
  return { location: { kind: "file", path: "/n.md" }, back: [], forward: [], opener };
}
function locationForPathOf(path: string) {
  return { kind: "file" as const, path };
}
