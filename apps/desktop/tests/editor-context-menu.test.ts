import { describe, expect, test, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/menu/menu", () => ({ Menu: { new: vi.fn() } }));
vi.mock("@tauri-apps/api/menu/predefinedMenuItem", () => ({
  PredefinedMenuItem: { new: vi.fn() },
}));
vi.mock("@tauri-apps/api/menu/menuItem", () => ({ MenuItem: { new: vi.fn() } }));
vi.mock("@tauri-apps/api/menu/submenu", () => ({ Submenu: { new: vi.fn() } }));

import { Menu } from "@tauri-apps/api/menu/menu";
import { MenuItem } from "@tauri-apps/api/menu/menuItem";
import {
  buildEditorBodyMenuItemsSpec,
  buildTabMenuItemsSpec,
  buildTitleMenuItemsSpec,
  menuPointBelow,
  menuPointFromEvent,
  showNativeContextMenu,
  type EditorBodyMenuHandlers,
  type TabMenuHandlers,
  type TitleMenuHandlers,
} from "../src/components/editor-area/editor-context-menu";

function makeBodyHandlers(): EditorBodyMenuHandlers & { calls: string[] } {
  const calls: string[] = [];
  return {
    calls,
    onCut: () => calls.push("cut"),
    onCopy: () => calls.push("copy"),
    onPaste: () => calls.push("paste"),
    onSelectAll: () => calls.push("select-all"),
    onOpenLink: () => calls.push("open-link"),
    onOpenLinkInNewTab: () => calls.push("open-link-new-tab"),
    onCopyLink: () => calls.push("copy-link"),
  };
}

function makeTabHandlers(): TabMenuHandlers & { calls: string[] } {
  const calls: string[] = [];
  return {
    calls,
    onTogglePin: () => calls.push("toggle-pin"),
    onClose: () => calls.push("close"),
    onCloseOthers: () => calls.push("close-others"),
    onCloseAll: () => calls.push("close-all"),
    onRevealInSidebar: () => void calls.push("reveal-in-sidebar"),
    onCopyPath: () => void calls.push("copy-path"),
  };
}

function makeTitleHandlers(): TitleMenuHandlers & { calls: string[] } {
  const calls: string[] = [];
  return {
    calls,
    onRename: () => calls.push("rename"),
    onReveal: () => calls.push("reveal"),
    onCopyPath: () => calls.push("copy-path"),
  };
}

describe("menu points", () => {
  test("a click's point is its client position", () => {
    expect(menuPointFromEvent({ clientX: 321, clientY: 654 })).toEqual({ x: 321, y: 654 });
  });

  test("an element's point is its bottom-left corner", () => {
    const el = {
      getBoundingClientRect: () => ({ left: 12, bottom: 36 }),
    } as unknown as Element;
    expect(menuPointBelow(el)).toEqual({ x: 12, y: 36 });
  });
});

describe("showNativeContextMenu", () => {
  test("opens at the given point, never at the window centre on Wayland", async () => {
    const popup = vi.fn(async () => {});
    vi.mocked(Menu.new).mockResolvedValue({ popup } as never);
    vi.mocked(MenuItem.new).mockResolvedValue({} as never);

    await showNativeContextMenu([{ kind: "item", id: "open", text: "Open", action: () => {} }], {
      x: 120,
      y: 34,
    });

    expect(popup).toHaveBeenCalledWith(expect.objectContaining({ x: 120, y: 34 }));
  });

  test("without a point it keeps the pointer placement (X11 and macOS)", async () => {
    const popup = vi.fn(async () => {});
    vi.mocked(Menu.new).mockResolvedValue({ popup } as never);
    vi.mocked(MenuItem.new).mockResolvedValue({} as never);

    await showNativeContextMenu([{ kind: "item", id: "open", text: "Open", action: () => {} }]);

    expect(popup).toHaveBeenCalledWith();
  });
});

describe("buildEditorBodyMenuItemsSpec", () => {
  test("emits base items without link actions when hasLink is false", () => {
    const spec = buildEditorBodyMenuItemsSpec(makeBodyHandlers(), false);
    const summary = spec.map((e) =>
      e.kind === "separator" ? "---" : e.kind === "submenu" ? `[${e.text}]` : e.id,
    );
    expect(summary).toEqual(["cut", "copy", "paste", "---", "select-all"]);
  });

  test("offers Copy as rich text right after Copy when it is handled", () => {
    const handlers = { ...makeBodyHandlers(), onCopyRich: () => {} };
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const items = spec.flatMap((e) => (e.kind === "item" ? [`${e.id}:${e.text}`] : []));
    expect(items.slice(0, 4)).toEqual([
      "cut:Cut",
      "copy:Copy",
      "copy-rich:Copy as rich text",
      "paste:Paste",
    ]);
  });

  test("appends link actions when hasLink is true", () => {
    const spec = buildEditorBodyMenuItemsSpec(makeBodyHandlers(), true);
    const summary = spec.map((e) =>
      e.kind === "separator" ? "---" : e.kind === "submenu" ? `[${e.text}]` : e.id,
    );
    expect(summary).toEqual([
      "cut",
      "copy",
      "paste",
      "---",
      "select-all",
      "---",
      "open-link",
      "open-link-new-tab",
      "copy-link",
    ]);
  });

  test("feature items come after every core item behind one separator, never doubled", () => {
    const extra = [{ kind: "item", id: "f.x", text: "X", action: () => {} }] as const;
    for (const hasLink of [false, true]) {
      const spec = buildEditorBodyMenuItemsSpec(makeBodyHandlers(), hasLink, extra);
      const kinds = spec.map((e) => e.kind);
      expect(spec.at(-1)).toMatchObject({ id: "f.x" });
      expect(spec.at(-2)).toEqual({ kind: "separator" });
      expect(kinds.some((k, i) => k === "separator" && kinds[i + 1] === "separator")).toBe(false);
    }
    // no feature item: the core menu is unchanged
    expect(buildEditorBodyMenuItemsSpec(makeBodyHandlers(), false, []).map((e) => e.kind)).toEqual(
      buildEditorBodyMenuItemsSpec(makeBodyHandlers(), false).map((e) => e.kind),
    );
  });

  test("each item invokes the matching handler", () => {
    const handlers = makeBodyHandlers();
    const spec = buildEditorBodyMenuItemsSpec(handlers, true);
    for (const entry of spec) {
      if (entry.kind === "item") entry.action();
    }
    expect(handlers.calls).toEqual([
      "cut",
      "copy",
      "paste",
      "select-all",
      "open-link",
      "open-link-new-tab",
      "copy-link",
    ]);
  });

  test("no submenus when onRunCommand is not provided", () => {
    const spec = buildEditorBodyMenuItemsSpec(makeBodyHandlers(), false);
    const submenus = spec.filter((e) => e.kind === "submenu");
    expect(submenus).toHaveLength(0);
  });

  test("includes Format, Paragraph, Insert submenus when onRunCommand is provided", () => {
    const handlers = makeBodyHandlers();
    handlers.onRunCommand = () => {};
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const topLevel = spec
      .filter((e) => e.kind !== "separator")
      .map((e) => (e.kind === "submenu" ? `[${e.text}]` : e.id));
    expect(topLevel).toEqual([
      "cut",
      "copy",
      "paste",
      "[Format]",
      "[Paragraph]",
      "[Insert]",
      "select-all",
    ]);
  });

  test("Format submenu contains expected items", () => {
    const handlers = makeBodyHandlers();
    handlers.onRunCommand = () => {};
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const formatSubmenu = spec.find((e) => e.kind === "submenu" && e.text === "Format");
    expect(formatSubmenu).toBeDefined();
    if (formatSubmenu?.kind !== "submenu") throw new Error("expected submenu");
    const items = formatSubmenu.items.filter((e) => e.kind === "item").map((e) => e.id);
    expect(items).toContain("fmt.bold");
    expect(items).toContain("fmt.italic");
    expect(items).toContain("fmt.strikethrough");
    expect(items).toContain("fmt.code");
    expect(items).toContain("fmt.link");
    expect(items).toContain("fmt.clear");
  });

  test("Paragraph submenu contains heading and list items", () => {
    const handlers = makeBodyHandlers();
    handlers.onRunCommand = () => {};
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const paraSubmenu = spec.find((e) => e.kind === "submenu" && e.text === "Paragraph");
    expect(paraSubmenu).toBeDefined();
    if (paraSubmenu?.kind !== "submenu") throw new Error("expected submenu");
    const items = paraSubmenu.items.filter((e) => e.kind === "item").map((e) => e.id);
    expect(items).toContain("para.h1");
    expect(items).toContain("para.h6");
    expect(items).toContain("para.bullet");
    expect(items).toContain("para.numbered");
    expect(items).toContain("para.task");
    expect(items).toContain("para.blockquote");
    expect(items).toContain("para.codeblock");
  });

  test("Insert submenu contains expected items", () => {
    const handlers = makeBodyHandlers();
    handlers.onRunCommand = () => {};
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const insertSubmenu = spec.find((e) => e.kind === "submenu" && e.text === "Insert");
    expect(insertSubmenu).toBeDefined();
    if (insertSubmenu?.kind !== "submenu") throw new Error("expected submenu");
    const items = insertSubmenu.items.filter((e) => e.kind === "item").map((e) => e.id);
    expect(items).toContain("ins.link");
    expect(items).toContain("ins.table");
    expect(items).toContain("ins.hr");
    expect(items).toContain("ins.footnote");
    expect(items).toContain("ins.date");
    expect(items).toContain("ins.time");
  });

  test("submenu items have accelerator strings", () => {
    const handlers = makeBodyHandlers();
    handlers.onRunCommand = () => {};
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const formatSubmenu = spec.find((e) => e.kind === "submenu" && e.text === "Format");
    if (formatSubmenu?.kind !== "submenu") throw new Error("expected submenu");
    const bold = formatSubmenu.items.find((e) => e.kind === "item" && e.id === "fmt.bold");
    expect(bold && bold.kind === "item" ? bold.accelerator : undefined).toBe("CmdOrCtrl+B");
  });

  test("onRunCommand callback is invoked with correct id", () => {
    const calls: string[] = [];
    const handlers = makeBodyHandlers();
    handlers.onRunCommand = (id: string) => calls.push(id);
    const spec = buildEditorBodyMenuItemsSpec(handlers, false);
    const formatSubmenu = spec.find((e) => e.kind === "submenu" && e.text === "Format");
    if (formatSubmenu?.kind !== "submenu") throw new Error("expected submenu");
    const bold = formatSubmenu.items.find((e) => e.kind === "item" && e.id === "fmt.bold");
    if (bold?.kind === "item") bold.action();
    expect(calls).toEqual(["format.bold"]);
  });
});

describe("buildTabMenuItemsSpec", () => {
  test("emits items in the spec order with separator", () => {
    const spec = buildTabMenuItemsSpec(makeTabHandlers());
    const summary = spec.map((e) => (e.kind === "separator" ? "---" : `${e.id}:${e.text}`));
    expect(summary).toEqual([
      "pin:Pin tab",
      "---",
      "close:Close",
      "close-others:Close others",
      "close-all:Close all",
      "---",
      "reveal-in-sidebar:Reveal in sidebar",
      "copy-path:Copy path",
    ]);
  });

  test("a markdown note adds Set display title, before the reveal group", () => {
    const calls: string[] = [];
    const spec = buildTabMenuItemsSpec({
      ...makeTabHandlers(),
      onSetDisplayTitle: () => calls.push("title"),
    });
    const summary = spec.map((e) => (e.kind === "separator" ? "---" : `${e.id}:${e.text}`));
    expect(summary).toContain("set-display-title:Set display title...");
    expect(summary.indexOf("set-display-title:Set display title...")).toBeLessThan(
      summary.indexOf("reveal-in-sidebar:Reveal in sidebar"),
    );
    const item = spec.find((e) => e.kind === "item" && e.id === "set-display-title");
    if (item?.kind === "item") item.action();
    expect(calls).toEqual(["title"]);
  });

  const state = {
    pinned: false,
    pinnable: true,
    closeOthersEnabled: true,
    closeAllEnabled: true,
  };
  const enabledOf = (spec: ReturnType<typeof buildTabMenuItemsSpec>, id: string) => {
    const entry = spec.find((e) => e.kind === "item" && e.id === id);
    return entry && entry.kind === "item" ? entry.enabled !== false : null;
  };

  test("a pinned tab offers Unpin tab and a disabled Close", () => {
    const spec = buildTabMenuItemsSpec(makeTabHandlers(), { ...state, pinned: true });
    const first = spec[0]!;
    expect(first.kind === "item" ? `${first.id}:${first.text}` : null).toBe("unpin:Unpin tab");
    expect(enabledOf(spec, "close")).toBe(false);
    expect(enabledOf(buildTabMenuItemsSpec(makeTabHandlers(), state), "close")).toBe(true);
  });

  test("the new-tab page gets no pin item", () => {
    const spec = buildTabMenuItemsSpec(makeTabHandlers(), { ...state, pinnable: false });
    expect(spec.some((e) => e.kind === "item" && (e.id === "pin" || e.id === "unpin"))).toBe(false);
    expect(spec[0]).toMatchObject({ kind: "item", id: "close" });
  });

  test("Close others and Close all are disabled when nothing would close", () => {
    const spec = buildTabMenuItemsSpec(makeTabHandlers(), {
      ...state,
      closeOthersEnabled: false,
      closeAllEnabled: false,
    });
    expect(enabledOf(spec, "close-others")).toBe(false);
    expect(enabledOf(spec, "close-all")).toBe(false);
  });

  test("a tab with no file leaves out Reveal in sidebar and Copy path", () => {
    const { onRevealInSidebar: _r, onCopyPath: _c, ...handlers } = makeTabHandlers();
    const spec = buildTabMenuItemsSpec(handlers, state);
    expect(spec.some((e) => e.kind === "item" && e.id === "copy-path")).toBe(false);
    expect(spec.at(-1)).toMatchObject({ id: "close-all" });
  });

  test("each item invokes the matching handler", () => {
    const handlers = makeTabHandlers();
    const spec = buildTabMenuItemsSpec(handlers);
    for (const entry of spec) {
      if (entry.kind === "item") entry.action();
    }
    expect(handlers.calls).toEqual([
      "toggle-pin",
      "close",
      "close-others",
      "close-all",
      "reveal-in-sidebar",
      "copy-path",
    ]);
  });
});

describe("buildTitleMenuItemsSpec", () => {
  test("uses platform-specific reveal label", () => {
    const macSpec = buildTitleMenuItemsSpec(makeTitleHandlers(), "macos");
    const reveal = macSpec.find((e) => e.kind === "item" && e.id === "reveal");
    expect(reveal && reveal.kind === "item" ? reveal.text : null).toBe("Reveal in Finder");

    const winSpec = buildTitleMenuItemsSpec(makeTitleHandlers(), "windows");
    const winReveal = winSpec.find((e) => e.kind === "item" && e.id === "reveal");
    expect(winReveal && winReveal.kind === "item" ? winReveal.text : null).toBe(
      "Reveal in Explorer",
    );
  });

  test("each item invokes the matching handler", () => {
    const handlers = makeTitleHandlers();
    const spec = buildTitleMenuItemsSpec(handlers, "linux");
    for (const entry of spec) {
      if (entry.kind === "item") entry.action();
    }
    expect(handlers.calls).toEqual(["rename", "reveal", "copy-path"]);
  });
});
