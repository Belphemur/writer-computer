import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const m = vi.hoisted(() => ({
  open: new Set<string>(),
  renamed: [] as [string, string][],
  pinned: [] as [string, string][],
  root: "/vault" as string | null,
  reload: vi.fn(),
  read: vi.fn(async (_p: string) => ({ path: "", content: "---\nnew\n---", modified_at: 0 })),
}));
vi.mock("@/hooks/editor-api", () => ({
  getOpenFile: (p: string) => (m.open.has(p) ? {} : null),
  reloadFromDisk: (p: string, c: string) => m.reload(p, c),
  followFileMove: (from: string, to: string) => {
    m.renamed.push([from, to]);
    m.pinned.push([from, to]);
    if (m.open.delete(from)) m.open.add(to);
  },
}));
vi.mock("@/hooks/workspace-api", () => ({ getWorkspaceRoot: () => m.root }));
vi.mock("@/lib/tauri", () => ({ readFile: (p: string) => m.read(p) }));

import {
  followChatNoteRename,
  reloadChatNoteIfOpen,
} from "@features/agent/web/lib/chat-editor-sync";

describe("reloading a saved chat note in an open editor tab", () => {
  beforeEach(() => {
    m.open.clear();
    m.renamed.length = 0;
    m.pinned.length = 0;
    m.root = "/vault";
    m.reload.mockClear();
    m.read.mockClear();
  });

  it("re-reads the note and hands it to the editor when its tab is open", async () => {
    m.open.add("/vault/Projects/Demo/.chats/a.md");
    expect(await reloadChatNoteIfOpen("Projects/Demo/.chats/a.md")).toBe(true);
    expect(m.read).toHaveBeenCalledWith("/vault/Projects/Demo/.chats/a.md");
    expect(m.reload).toHaveBeenCalledWith("/vault/Projects/Demo/.chats/a.md", "---\nnew\n---");
  });

  it("does nothing, and reads nothing, when no tab shows the note or there is no vault", async () => {
    expect(await reloadChatNoteIfOpen("x/.chats/a.md")).toBe(false);
    m.root = null;
    expect(await reloadChatNoteIfOpen("x/.chats/a.md")).toBe(false);
    expect(m.read).not.toHaveBeenCalled();
    expect(m.reload).not.toHaveBeenCalled();
  });

  it("copes with a vault root that ends in a slash", async () => {
    m.root = "/vault/";
    m.open.add("/vault/a/.chats/b.md");
    expect(await reloadChatNoteIfOpen("a/.chats/b.md")).toBe(true);
  });

  it("a renamed note: the open tab and the pinned file follow it and the tab is read again", async () => {
    m.open.add("/vault/a/.chats/old.md");
    followChatNoteRename("a/.chats/old.md", "a/.chats/new.md");
    expect(m.renamed).toEqual([["/vault/a/.chats/old.md", "/vault/a/.chats/new.md"]]);
    expect(m.pinned).toEqual([["/vault/a/.chats/old.md", "/vault/a/.chats/new.md"]]);
    await vi.waitFor(() =>
      expect(m.reload).toHaveBeenCalledWith("/vault/a/.chats/new.md", "---\nnew\n---"),
    );
  });

  it("a note that kept its name, or no vault, follows nothing", () => {
    followChatNoteRename("a/.chats/same.md", "a/.chats/same.md");
    m.root = null;
    followChatNoteRename("a/.chats/old.md", "a/.chats/new.md");
    expect(m.renamed).toEqual([]);
    expect(m.pinned).toEqual([]);
  });
});
