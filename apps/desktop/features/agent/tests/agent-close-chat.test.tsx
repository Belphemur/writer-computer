// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const h = vi.hoisted(() => ({
  ask: vi.fn(),
  closeAgentChat: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: h.ask, open: vi.fn(), save: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }));
vi.mock("@features/agent/web/hooks/agent-api", () => ({
  closeAgentChat: h.closeAgentChat,
  branchAgentChat: vi.fn(),
  selectAgentChat: vi.fn(),
  startNewAgentChat: vi.fn(),
}));

import { requestCloseChat } from "@features/agent/web/components/chat-tabs";

/** The native dialogs the test answers itself, in the order they opened. */
function dialogs() {
  const open: ((answer: boolean) => void)[] = [];
  h.ask.mockImplementation(
    () =>
      new Promise<boolean>((resolve) => {
        open.push(resolve);
      }),
  );
  return open;
}

describe("requestCloseChat", () => {
  beforeEach(() => {
    h.ask.mockReset();
    h.closeAgentChat.mockReset();
  });

  it("three clicks on a busy chat open one dialog and close the chat once on yes", async () => {
    const open = dialogs();
    const first = requestCloseChat("c1", true);
    const second = requestCloseChat("c1", true);
    const third = requestCloseChat("c1", true);
    expect(h.ask).toHaveBeenCalledTimes(1);
    open[0]!(true);
    await Promise.all([first, second, third]);
    expect(h.closeAgentChat).toHaveBeenCalledTimes(1);
    expect(h.closeAgentChat).toHaveBeenCalledWith("c1");
  });

  it("a no leaves the chat open and a later close asks again", async () => {
    const open = dialogs();
    const first = requestCloseChat("c1", true);
    open[0]!(false);
    await first;
    expect(h.closeAgentChat).not.toHaveBeenCalled();
    const again = requestCloseChat("c1", true);
    expect(h.ask).toHaveBeenCalledTimes(2);
    open[1]!(true);
    await again;
    expect(h.closeAgentChat).toHaveBeenCalledTimes(1);
  });

  it("another chat can be asked while the first one's dialog is open", async () => {
    const open = dialogs();
    const a = requestCloseChat("c1", true);
    const b = requestCloseChat("c2", true);
    expect(h.ask).toHaveBeenCalledTimes(2);
    open[0]!(true);
    open[1]!(false);
    await Promise.all([a, b]);
    expect(h.closeAgentChat.mock.calls).toEqual([["c1"]]);
  });

  it("a repeat that finds the chat idle meanwhile waits out the open dialog", async () => {
    const open = dialogs();
    const first = requestCloseChat("c1", true);
    // the turn finished while the question was up: the repeat sees an idle chat
    await requestCloseChat("c1", false);
    expect(h.closeAgentChat).not.toHaveBeenCalled();
    open[0]!(false);
    await first;
    expect(h.closeAgentChat).not.toHaveBeenCalled();
  });

  it("an idle chat closes at once with no dialog", async () => {
    dialogs();
    await requestCloseChat("c1", false);
    expect(h.ask).not.toHaveBeenCalled();
    expect(h.closeAgentChat).toHaveBeenCalledTimes(1);
  });
});
