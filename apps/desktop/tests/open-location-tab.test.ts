// `openLocationTab`: the one way a keyed page kind (the git History tab, an agent chat's Session
// changes) is opened; every open shows its tab. A new kind declares its `tabKey` in the page-kind
// registry and needs nothing here.
// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));

import { invoke } from "@tauri-apps/api/core";
import { openFileInNewTab, openLocationTab } from "../src/hooks/editor-api";
import {
  deserializeLocation,
  pageKind,
  serializeLocation,
} from "../src/components/editor-area/page-kinds";
import { useEditorStore } from "../src/stores/editor-store";

const state = () => useEditorStore.getState();
const locations = () => state().tabs.map((t) => t.location);

function seed(active = 0) {
  const tabs = ["/v/a.md", "/v/b.md"].map((path, i) => ({
    id: `t${i}`,
    location: { kind: "file" as const, path },
    back: [],
    forward: [],
  }));
  useEditorStore.setState({
    openFiles: new Map(),
    tabs,
    closedTabs: [],
    activeTabId: tabs[active]!.id,
    activeFilePath: tabs[active]!.location.path,
  });
}

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
    if (cmd === "read_file") {
      const path = (args as { path: string }).path;
      return { path, content: `# ${path}`, modified_at: 1 };
    }
    return undefined;
  });
});

describe("openLocationTab", () => {
  const ids = () => state().tabs.map((t) => t.id);
  const active = () => state().tabs.find((t) => t.id === state().activeTabId)!;

  it("places a new tab like a link's: right after the active tab, active, with it as opener", () => {
    seed();
    openLocationTab({ kind: "git-history", path: "/v/a.md" });
    expect(locations()[1]).toEqual({ kind: "git-history", path: "/v/a.md" });
    expect(ids()).toEqual(["t0", active().id, "t1"]);
    expect(active().opener).toBe("t0");
  });

  it("replaces an active launcher tab, with no opener", () => {
    useEditorStore.setState({
      tabs: [{ id: "l", location: { kind: "launcher" }, back: [], forward: [] }],
      activeTabId: "l",
      activeFilePath: null,
    });
    openLocationTab({ kind: "git-history", path: "/v/a.md" });
    expect(locations()).toEqual([{ kind: "git-history", path: "/v/a.md" }]);
    expect(state().activeTabId).toBe("l");
    expect(active().opener).toBeUndefined();
  });

  it("one tab per file and per version: a second open re-targets and focuses it", () => {
    seed();
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r1" });
    const historyId = state().activeTabId!;
    state().setActiveTab("t1");
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r2" });
    expect(state().tabs).toHaveLength(3);
    expect(active().id).toBe(historyId);
    expect(active().location).toEqual({ kind: "git-history", path: "/v/a.md", rev: "r2" });
    expect(active().cameFrom).toBe("t1"); // Navigate back returns to where it was opened
    // a version view of the same file is another tab, one per version
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r3", version: true });
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r4", version: true });
    expect(state().tabs).toHaveLength(5);
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r3", version: true });
    expect(state().tabs).toHaveLength(5);
    expect(active().location).toMatchObject({ rev: "r3", version: true });
  });

  it("a re-target is a navigation: it drops the back mark, not the close target", () => {
    seed();
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r1" });
    const historyId = state().activeTabId!;
    state().setActiveTab("t1");
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r2" }); // focuses it from t1
    expect(active().cameFrom).toBe("t1");
    openLocationTab({ kind: "git-history", path: "/v/a.md", rev: "r3" }); // already active
    expect(state().activeTabId).toBe(historyId);
    expect(active().cameFrom).toBeUndefined();
    expect(active().closeTo).toBe("t1");
  });

  it("the merge view is one tab per file: a second open focuses it", () => {
    seed();
    openLocationTab({ kind: "git-merge", path: "/v/a.md" });
    const mergeA = state().activeTabId!;
    openLocationTab({ kind: "git-merge", path: "/v/b.md" });
    openLocationTab({ kind: "git-merge", path: "/v/a.md" });
    expect(state().tabs).toHaveLength(4);
    expect(state().activeTabId).toBe(mergeA);
  });

  it("a kind without a tab key opens a new tab each time", () => {
    seed();
    openLocationTab({ kind: "file", path: "/v/c.md" });
    openLocationTab({ kind: "file", path: "/v/c.md" });
    expect(state().tabs).toHaveLength(4);
  });

  it("a note's Open in new tab goes through the same placement", async () => {
    seed();
    await openFileInNewTab("/v/c.md");
    expect(locations()[1]).toEqual({ kind: "file", path: "/v/c.md" });
    expect(active().opener).toBe("t0");
  });
});

describe("the git-merge page kind", () => {
  const location = { kind: "git-merge" as const, path: "/v/Plans/Note.md" };

  it("is titled after the file, belongs to the git feature and follows the file", () => {
    const k = pageKind(location);
    expect(k.title(location)).toBe("Resolve: Note");
    expect(k.feature).toBe("git");
    expect(k.loadsDocument).toBe(false);
    expect(k.paths(location)).toEqual(["/v/Plans/Note.md"]);
    expect(k.forPath("/v/Plans/Note.md")).toBeNull();
    expect(k.rewritePath(location, "/v/Plans/Note.md", "/v/Plans/New.md")).toEqual({
      ...location,
      path: "/v/Plans/New.md",
    });
    expect(k.removePath(location, "/v/Plans/Note.md")).toBeNull();
    expect(k.removePath(location, "/v/Other.md")).toEqual(location);
  });

  it("round-trips through the session", () => {
    expect(deserializeLocation(serializeLocation(location))).toEqual(location);
    expect(deserializeLocation({ kind: "git-merge" })).toBeNull();
  });
});
