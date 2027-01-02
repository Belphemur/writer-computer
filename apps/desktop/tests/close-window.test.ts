// The close flow always reaches the destroy and never loses text (issue #10): every dirty file is
// written through the normal save before the window goes, a save that rejects or hangs never keeps
// the window open, and every close trigger lands on the same flush.
// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const tauri = vi.hoisted(() => ({
  writeFile: vi.fn(),
  destroyWindow: vi.fn(),
  closeWorkspace: vi.fn(),
}));
vi.mock("@/lib/tauri", () => tauri);
const events = vi.hoisted(() => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
  here: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: events.listen }));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({ listen: events.here }),
}));
const log = vi.hoisted(() => ({ warn: vi.fn() }));
vi.mock("@/lib/logger", () => ({
  logger: { log: vi.fn(), warn: log.warn, error: vi.fn(), flush: vi.fn() },
}));

type Open = {
  content: string;
  frontmatter: string | null;
  isDirty: boolean;
  diskContent: string;
  saveError?: string;
};

import { CLOSE_FLUSH_LIMIT_MS, CLOSE_REQUESTED_EVENT, flushThenDestroy } from "@/lib/close-window";
import { registerSaveStore, scheduleSave } from "@/lib/save";
import { MENU_EVENT_HANDLERS, useMenuEvents } from "@/hooks/use-menu-events";
import { registerBeforeWindowClose } from "@/lib/features/before-window-close";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { saveAndDestroyWindow } from "@/stores/window-close";
import { useEditorStore } from "@/stores/editor-store";
import { SECRET_ENTRY_FAILED } from "@/lib/secrets-client";
import { useEditorNoticeStore } from "@/components/editor-area/editor-notice-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

// a fresh path per test: the save engine keeps a controller per path (a hung save stays in flight)
let PATH = "";
let n = 0;
let file: Open;
let disk: string;

beforeEach(() => {
  vi.clearAllMocks();
  PATH = `/vault/${++n}.md`;
  disk = "one";
  file = { content: "one", frontmatter: null, isDirty: false, diskContent: "one" };
  useEditorStore.setState({ openFiles: new Map([[PATH, file as never]]) });
  tauri.writeFile.mockImplementation(async (_p: string, text: string) => {
    disk = text;
  });
  tauri.destroyWindow.mockResolvedValue(undefined);
  registerSaveStore({
    getOpenFile: () => file as never,
    markSaved: (_p, d, newer) => {
      file.diskContent = d;
      file.isDirty = newer;
    },
    setSaveError: (_p, error) => {
      file.saveError = error;
    },
  });
});
afterEach(() => {
  vi.useRealTimers();
});

describe("flushThenDestroy", () => {
  it("destroys after a flush that resolves", async () => {
    const destroy = vi.fn(() => Promise.resolve());
    await flushThenDestroy(() => Promise.resolve(), destroy);
    expect(destroy).toHaveBeenCalledTimes(1);
  });

  it("destroys when the flush rejects, and logs it", async () => {
    const destroy = vi.fn(() => Promise.resolve());
    await flushThenDestroy(() => Promise.reject(new Error("disk full")), destroy);
    expect(destroy).toHaveBeenCalledTimes(1);
    expect(log.warn).toHaveBeenCalled();
  });

  it("destroys when the flush throws synchronously", async () => {
    const destroy = vi.fn(() => Promise.resolve());
    await flushThenDestroy(() => {
      throw new Error("boom");
    }, destroy);
    expect(destroy).toHaveBeenCalledTimes(1);
  });

  it("destroys when the flush never settles, and logs the timeout", async () => {
    const destroy = vi.fn(() => Promise.resolve());
    await flushThenDestroy(() => new Promise(() => {}), destroy, 20);
    expect(destroy).toHaveBeenCalledTimes(1);
    expect(log.warn).toHaveBeenCalled();
  });
});

describe("saveAndDestroyWindow", () => {
  it("writes a dirty file with a pending throttled save before the window is destroyed", async () => {
    // a save in flight, an edit during it, so the follow-up save waits on the throttle timer
    let finish: () => void = () => {};
    tauri.writeFile.mockImplementationOnce(
      (_p: string, text: string) =>
        new Promise<void>((resolve) => {
          finish = () => {
            disk = text;
            resolve();
          };
        }),
    );
    file.content = "two";
    file.isDirty = true;
    scheduleSave(PATH);
    file.content = "three";
    file.isDirty = true;
    scheduleSave(PATH);
    finish();
    await vi.waitFor(() => expect(disk).toBe("two"));
    await new Promise((r) => setTimeout(r, 20));
    expect(disk).toBe("two");
    expect(file.isDirty).toBe(true);
    const order: string[] = [];
    tauri.writeFile.mockImplementation(async (_p: string, text: string) => {
      disk = text;
      order.push("write");
    });
    tauri.destroyWindow.mockImplementation(async () => {
      order.push("destroy");
    });
    await saveAndDestroyWindow();
    expect(disk).toBe("three");
    expect(order).toEqual(["write", "destroy"]);
  });

  it("destroys the window even when a save never completes", async () => {
    vi.useFakeTimers();
    file.content = "stuck";
    file.isDirty = true;
    tauri.writeFile.mockImplementation(() => new Promise(() => {}));
    const closed = saveAndDestroyWindow();
    await vi.advanceTimersByTimeAsync(5_001);
    await closed;
    expect(tauri.destroyWindow).toHaveBeenCalledTimes(1);
  });

  it("destroys the window when a save rejects", async () => {
    file.content = "x";
    file.isDirty = true;
    tauri.writeFile.mockRejectedValue(new Error("read-only"));
    await saveAndDestroyWindow();
    expect(tauri.destroyWindow).toHaveBeenCalledTimes(1);
  });
});

describe("Close workspace", () => {
  it("writes a dirty file with a pending throttled save before the editor state is cleared", async () => {
    // a save in flight, an edit during it: the follow-up waits on the throttle timer
    let finish: () => void = () => {};
    tauri.writeFile.mockImplementationOnce(
      (_p: string, text: string) =>
        new Promise<void>((resolve) => {
          finish = () => {
            disk = text;
            resolve();
          };
        }),
    );
    file.content = "two";
    file.isDirty = true;
    scheduleSave(PATH);
    file.content = "three";
    file.isDirty = true;
    scheduleSave(PATH);
    finish();
    await vi.waitFor(() => expect(disk).toBe("two"));
    await new Promise((r) => setTimeout(r, 20));
    const order: string[] = [];
    tauri.writeFile.mockImplementation(async (_p: string, text: string) => {
      disk = text;
      order.push("write");
    });
    tauri.closeWorkspace.mockImplementation(async () => {
      order.push(`close (${useEditorStore.getState().openFiles.size} open)`);
    });
    useWorkspaceStore.setState({ root: "/vault" });
    await useWorkspaceStore.getState().closeWorkspace();
    expect(disk).toBe("three");
    expect(order).toEqual(["write", "close (1 open)"]);
    expect(useEditorStore.getState().openFiles.size).toBe(0);
  });
});

describe("one close path", () => {
  it("the close request event runs the flush and then destroys the window", async () => {
    file.content = "evt";
    file.isDirty = true;
    MENU_EVENT_HANDLERS[CLOSE_REQUESTED_EVENT]();
    await vi.waitFor(() => expect(tauri.destroyWindow).toHaveBeenCalledTimes(1));
    expect(disk).toBe("evt");
  });

  it("Writer's own close controls only ask Rust to close; neither destroys the window itself", () => {
    for (const rel of [
      "src/components/window-controls.tsx",
      "src/lib/keybindings/core-bindings.ts",
    ]) {
      const text = readFileSync(rel, "utf8");
      expect(text, rel).toMatch(/closeWindow\(\)/);
      expect(text, rel).not.toMatch(/destroyWindow|requestWindowClose/);
    }
  });

  it("the close request is heard on this window only, never through the global listen", async () => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    events.here.mockResolvedValue(() => {});
    const Probe = () => {
      useMenuEvents();
      return null;
    };
    const root = createRoot(document.createElement("div"));
    await act(async () => root.render(createElement(Probe)));
    const heard = events.here.mock.calls.map((c) => (c as unknown[])[0]);
    expect(heard).toContain(CLOSE_REQUESTED_EVENT);
    expect(heard).toContain("menu:open-preferences");
    expect(heard).toContain(SECRET_ENTRY_FAILED);
    expect(events.listen).not.toHaveBeenCalled();
    await act(async () => root.unmount());
  });

  it("a save the user had cancelled, and that failed, is told in the window that asked", () => {
    MENU_EVENT_HANDLERS[SECRET_ENTRY_FAILED]!({
      task: "save",
      name: "JIRA_TOKEN",
      message: "keychain locked",
    });
    expect(useEditorNoticeStore.getState().message).toBe(
      '"JIRA_TOKEN" was not saved: keychain locked',
    );
    // the native confirmation was declined after the Cancel: said in words, never with its code
    MENU_EVENT_HANDLERS[SECRET_ENTRY_FAILED]!({
      task: "save",
      name: "JIRA_TOKEN",
      message: "EPERM: not confirmed in the dialog; nothing was changed",
    });
    expect(useEditorNoticeStore.getState().message).toBe(
      '"JIRA_TOKEN" was not saved: not confirmed in the dialog; nothing was changed',
    );
    // an import and an export name no secret
    MENU_EVENT_HANDLERS[SECRET_ENTRY_FAILED]!({ task: "import", name: null, message: "EIO: full" });
    expect(useEditorNoticeStore.getState().message).toBe("The secrets were not imported: full");
    MENU_EVENT_HANDLERS[SECRET_ENTRY_FAILED]!({ task: "send", name: null, message: "EIO: full" });
    expect(useEditorNoticeStore.getState().message).toBe("The secrets were not sent: full");
    for (const task of ["send", "import"]) {
      const message = "ETIMEDOUT: no answer in time";
      MENU_EVENT_HANDLERS[SECRET_ENTRY_FAILED]!({ task, name: null, message });
      expect(useEditorNoticeStore.getState().message).toBe(
        "The secrets may have been saved: check the server.",
      );
    }
  });

  it("a registered flusher settles before the window is destroyed", async () => {
    const order: string[] = [];
    const off = registerBeforeWindowClose("test.slow", async () => {
      await new Promise((r) => setTimeout(r, 30));
      order.push("flusher");
    });
    tauri.destroyWindow.mockImplementation(async () => {
      order.push("destroy");
    });
    await saveAndDestroyWindow();
    off();
    expect(order).toEqual(["flusher", "destroy"]);
  });

  it("a failing flusher does not keep the others or the window from finishing", async () => {
    const ran: string[] = [];
    const a = registerBeforeWindowClose("test.bad", () => Promise.reject(new Error("no")));
    const b = registerBeforeWindowClose("test.good", () => void ran.push("good"));
    await saveAndDestroyWindow();
    a();
    b();
    expect(ran).toEqual(["good"]);
    expect(tauri.destroyWindow).toHaveBeenCalledTimes(1);
  });

  it("the web's flush bound is the Rust constant", () => {
    const rust = readFileSync("src-tauri/src/close.rs", "utf8");
    const m = /WEB_FLUSH_LIMIT: Duration = Duration::from_secs\((\d+)\)/.exec(rust);
    expect(Number(m?.[1]) * 1000).toBe(CLOSE_FLUSH_LIMIT_MS);
  });

  it("the event name is the one Rust emits", () => {
    const rust = readFileSync("src-tauri/src/close.rs", "utf8");
    expect(rust).toContain(`CLOSE_REQUESTED_EVENT: &str = "${CLOSE_REQUESTED_EVENT}"`);
  });
});
