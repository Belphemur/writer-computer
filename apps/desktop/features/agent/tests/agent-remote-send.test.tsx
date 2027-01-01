// @vitest-environment jsdom
// A message from the composer to a chat a server runs, with pictures and PDFs (ADR 2026-12-31 "take
// images in a server's chats ..."): who may write, what the chat's model takes, and what becomes of
// the text when the server refuses, does not answer, or the user takes the message back.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const hoisted = vi.hoisted(() => ({ saveImage: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => undefined),
  convertFileSrc: (p: string) => `asset://localhost${p}`,
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@features/agent/web/lib/chat-history-client", async (orig) => {
  const real = await orig<typeof import("@features/agent/web/lib/chat-history-client")>();
  return {
    ...real,
    chatHistoryClient: { ...real.chatHistoryClient, saveImage: hoisted.saveImage },
  };
});

import type {
  AgentRemoteChat,
  RemoteAnswer,
  RemoteChatMessage,
  RemoteChatTakes,
  RemoteFollowHandlers,
} from "@/lib/features/remote-chats";
import { createFeatureHost, defineFeature } from "@/lib/features/registry";
import { useEditorNoticeStore } from "@/components/editor-area/editor-notice-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { Composer } from "@features/agent/web/components/composer";
import { UserTurnCard } from "@features/agent/web/components/user-turn-card";
import { MAX_FILES } from "@features/agent/web/lib/chat-files";
import type { AgentEvent, ContextRef } from "@features/agent/web/lib/events";
import { createChat } from "@features/agent/web/lib/reduce";
import {
  adoptOwnedNote,
  CHAT_OWNERSHIP_REFUSED_NOTICE,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { attachRemoteChat, resetRemoteChatsForTests } from "@features/agent/web/stores/remote-chat";
import { resetRemoteSendsForTests } from "@features/agent/web/stores/remote-send";
import { composerView, pressKey } from "@features/agent/tests/helpers/agent-composer";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const host = createFeatureHost({ onError: () => {}, listen: (async () => () => {}) as never });
const ID = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const OWNER = "host-device-id";
const NOTE = `---
writer-chat-id: ${ID}
writer-chat-title: Remote chat
writer-chat-backend: claude
writer-chat-owner: ${OWNER}
writer-chat-owner-epoch: 2
writer-chat-owner-at: 1000
writer-chat-created: 1000
writer-chat-updated: 1000
writer-chat-turns: 1
---

## user · 2026-11-17 09:12
<!-- writer:msg {"id":"m1","at":1000} -->

hello there
`;
const IMAGE: ContextRef = { kind: "image", path: ".writer/chats/assets/a.png" };
const PDF: ContextRef = { kind: "document", path: "papers/b.pdf" };

type Sent = {
  message: RemoteChatMessage;
  progress: (sent: number, total: number) => void;
  answer: (a: RemoteAnswer | Error) => Promise<void>;
};

let sent: Sent[];
let gone: boolean;
let target: AgentRemoteChat<AgentEvent>;
let handlers: RemoteFollowHandlers<AgentEvent>;
let container: HTMLDivElement;
let root: Root;

const get = () => useAgentStore.getState();
const chat = () => get().chats[ID]!;
const draft = () => get().drafts[ID];
const settle = () => act(async () => void (await new Promise((r) => setTimeout(r, 20))));
const line = () => container.querySelector("[data-agent-remote-send]");
const button = (name: string) =>
  [...container.querySelectorAll("button")].find(
    (b) => b.textContent === name || b.getAttribute("aria-label") === name,
  );

function makeTarget(): AgentRemoteChat<AgentEvent> {
  return {
    ownerDeviceId: OWNER,
    hostName: "Studio Host",
    state: "remote-online",
    follow: vi.fn(async (_opts, h) => {
      handlers = h;
      return () => {};
    }),
    viewCard: vi.fn(async () => null),
    answerCard: vi.fn(async () => ({ state: "taken" as const })),
    enterSecret: vi.fn(async () => {}),
    send: vi.fn(
      (message, progress) =>
        new Promise<RemoteAnswer>((resolve, reject) => {
          const answer = async (a: RemoteAnswer | Error) => {
            if (a instanceof Error) reject(a);
            else resolve(a);
            await settle();
          };
          sent.push({ message, progress, answer });
        }),
    ),
    cancelSend: vi.fn(async () => gone),
    picture: vi.fn(async () => "data:image/png;base64,AAAA"),
    read: vi.fn(async () => ({ markdown: NOTE, summary: {} })),
    action: vi.fn(async () => ({})),
    takeOver: vi.fn(async () => ({ markdown: NOTE, epoch: 3 })),
    cancelTakeOver: vi.fn(async () => true),
    moveToServer: vi.fn(async () => ({ markdown: NOTE, epoch: 1 })),
  };
}

/** The chat is followed live; `takes`: what its server says it takes from here. */
async function follow(takes: RemoteChatTakes | null = {}) {
  await act(async () => void (await attachRemoteChat(ID, OWNER)));
  act(() =>
    handlers.onSnapshot({
      chatId: ID,
      ownerDeviceId: OWNER,
      ownerEpoch: 2,
      state: "idle",
      afterSeq: 0,
      stream: "run-1",
      events: [],
      resync: false,
      takes,
    }),
  );
  await settle();
}

const write = (text: string, mentions: ContextRef[] = []) =>
  act(() => get().setDraft(ID, { text, mentions, activeNote: false }));

async function press(extra: KeyboardEventInit = {}) {
  pressKey(composerView(container), "Enter", extra);
  await settle();
}

function Shown() {
  const shown = useAgentStore((s) => s.chats[ID]);
  const draft = useAgentStore((s) => s.drafts[ID]);
  return shown ? <Composer chat={shown} draft={draft} /> : null;
}

beforeEach(() => {
  sent = [];
  gone = true;
  target = makeTarget();
  hoisted.saveImage.mockReset();
  hoisted.saveImage.mockImplementation(async (_p: string | null, name: string) => ({
    path: `.writer/chats/assets/${name}`,
    name,
    copied: true,
    isDir: false,
  }));
  host.register(
    defineFeature({
      id: "fixture-remote",
      contributes: {
        agentRemoteChats: [{ id: "fixture-remote.remote", remoteChat: () => target }],
      },
    }),
  );
  useWorkspaceStore.setState({ root: "/v" });
  useAgentStore.setState({
    chats: {
      [ID]: {
        ...createChat(ID, { projectPath: null }),
        title: "Remote chat",
        ownershipRefused: true,
        state: "ended",
        localNotice: CHAT_OWNERSHIP_REFUSED_NOTICE,
      },
    },
    order: [ID],
    activeChatId: ID,
    notes: {},
    drafts: {},
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<Shown />));
});

afterEach(async () => {
  act(() => root.unmount());
  container.remove();
  resetRemoteSendsForTests();
  resetRemoteChatsForTests();
  useWorkspaceStore.setState({ root: null });
  for (const id of host.list()) await host.unregister(id);
});

describe("who may write to a server's chat", () => {
  it("is read-only until its server says that it takes messages", async () => {
    const disabled = () =>
      container.querySelector("[data-agent-composer-editor]")!.hasAttribute("data-disabled");
    write("look");
    expect(disabled()).toBe(true);
    await follow(null);
    expect(disabled()).toBe(true);
    expect(chat().localNotice).toBe(CHAT_OWNERSHIP_REFUSED_NOTICE);
    await press();
    expect(sent).toHaveLength(0);

    await follow({});
    expect(disabled()).toBe(false);
    expect(chat().localNotice).toBeNull();
    // the connection goes, or the chat is being taken over: no message now
    act(() => useAgentStore.setState({ chats: { [ID]: { ...chat(), remoteFollowing: false } } }));
    expect(disabled()).toBe(true);
    act(() =>
      useAgentStore.setState({
        chats: { [ID]: { ...chat(), remoteFollowing: true, remotePending: "taking-over" } },
      }),
    );
    expect(disabled()).toBe(true);
  });

  it("offers what the chat's model reads, and says the server's sentence for the rest", async () => {
    await follow({ noPdfs: "words cannot read PDFs" });
    write("look", [IMAGE]);
    const why = () => container.querySelector("[data-agent-cannot-read]")?.textContent;
    expect(why()).toBeUndefined();
    write("look", [IMAGE, PDF]);
    expect(why()).toBe("words cannot read PDFs");
    await press();
    await press({ metaKey: true });
    expect(sent).toHaveLength(0);
    expect(draft()?.mentions).toHaveLength(2);
  });

  it("attaches what is pasted with the limits of any chat", async () => {
    await follow();
    const files = Array.from(
      { length: MAX_FILES + 1 },
      (_, i) => new File([new Uint8Array(4)], `p${i}.png`, { type: "image/png" }),
    );
    const event = new Event("paste", { bubbles: true, cancelable: true });
    Object.assign(event, { clipboardData: { files, items: [], getData: () => "" } });
    composerView(container).contentDOM.dispatchEvent(event);
    await settle();
    expect(draft()?.mentions).toHaveLength(MAX_FILES);
    expect(useEditorNoticeStore.getState().message).toBe(
      `Not attached: At most ${MAX_FILES} files in one message`,
    );
  });
});

describe("a message on its way to a server's chat", () => {
  beforeEach(() => follow());

  it("carries the files apart, shows how far they are, and leaves the composer once it is taken", async () => {
    write("look at @Plan.md", [IMAGE, PDF, { kind: "note", path: "Plan.md" }]);
    await press();
    expect(sent).toHaveLength(1);
    const { message, progress, answer } = sent[0]!;
    expect(message).toMatchObject({ chatId: ID, text: "look at @Plan.md", again: false });
    expect(message.files).toEqual([".writer/chats/assets/a.png", "papers/b.pdf"]);
    expect(message.context).toEqual([{ kind: "note", path: "Plan.md" }]);
    expect(message.prompt).toContain("Plan.md");
    expect(message.prompt).not.toMatch(/a\.png|b\.pdf/);

    expect(line()?.textContent).toContain("Uploading 0%");
    act(() => progress(3, 8));
    expect(line()?.textContent).toContain("Uploading 37%");
    act(() => progress(8, 8));
    expect(line()?.textContent).toContain("Sending…");
    // one at a time, and what is written meanwhile stays
    await press();
    await press({ metaKey: true });
    expect(sent).toHaveLength(1);
    act(() => get().setDraft(ID, { text: "look at @Plan.md\n\nand then" }));
    await answer({ state: "taken" });
    expect(draft()).toMatchObject({ text: "and then", mentions: [] });
    expect(line()).toBeNull();
    // the chat's own note shows it, never a card made here
    expect(chat().turns).toHaveLength(1);
    expect(get().notes[ID]).toBeUndefined();
  });

  it("is sent by Cmd+Enter as by Enter", async () => {
    write("look");
    await press({ metaKey: true });
    expect(sent.map((s) => s.message.text)).toEqual(["look"]);
  });

  it("a refusal shows its sentence, keeps the text, and the next try is another message", async () => {
    write("look", [IMAGE]);
    await press();
    await sent[0]!.answer({ state: "refused", message: "words cannot read images" });
    expect(line()?.getAttribute("role")).toBe("alert");
    expect(line()?.textContent).toContain("words cannot read images");
    expect(draft()).toMatchObject({ text: "look", mentions: [IMAGE] });
    await press();
    expect(sent[1]!.message.messageId).not.toBe(sent[0]!.message.messageId);
    expect(sent[1]!.message.again).toBe(false);
    // a send that could not even begin is one too
    await sent[1]!.answer(new Error("the vault is not open"));
    expect(line()?.textContent).toContain("the vault is not open");
    act(() => button("Dismiss")!.click());
    expect(line()).toBeNull();
    expect(draft()?.text).toBe("look");
  });

  it("a lost answer is asked about as the same message; a changed one is another", async () => {
    write("look", [IMAGE]);
    await press();
    await sent[0]!.answer({ state: "unknown", message: "the connection was lost" });
    expect(line()?.textContent).toContain("It may have been sent (the connection was lost)");
    expect(draft()?.text).toBe("look");
    await press();
    expect(sent[1]!.message).toMatchObject({
      messageId: sent[0]!.message.messageId,
      again: true,
    });
    // what fails here says nothing of the first one: it is still the same message
    await sent[1]!.answer(new Error("the vault is not open"));
    expect(line()?.textContent).toContain("It may have been sent");
    await press();
    expect(sent[2]!.message.messageId).toBe(sent[0]!.message.messageId);
    await sent[2]!.answer({ state: "unknown", message: "the connection was lost" });

    write("look closer", [IMAGE]);
    await press();
    expect(sent[3]!.message.messageId).not.toBe(sent[0]!.message.messageId);
    expect(sent[3]!.message.again).toBe(false);
  });

  it("Cancel ends the wait at once, and the text stays", async () => {
    write("look", [IMAGE]);
    await press();
    act(() => button("Cancel")!.click());
    expect(line()).toBeNull();
    expect(target.cancelSend).toHaveBeenCalledWith(sent[0]!.message.messageId);
    await sent[0]!.answer({ state: "cancelled" });
    expect(line()).toBeNull();
    expect(draft()?.text).toBe("look");
    await press();
    expect(sent[1]!.message.messageId).not.toBe(sent[0]!.message.messageId);
  });

  it("Cancel that comes too late says so, and the late answer still counts", async () => {
    gone = false;
    write("look");
    await press();
    act(() => button("Cancel")!.click());
    expect(line()).toBeNull();
    await settle();
    expect(line()?.textContent).toContain("It may have been sent. Send again to check.");
    // the same text again waits for the message that is still out
    await press();
    expect(sent).toHaveLength(1);
    expect(line()?.textContent).toContain("Sending…");
    act(() => button("Cancel")!.click());
    await sent[0]!.answer({ state: "taken" });
    expect(draft()?.text).toBe("");
    expect(line()).toBeNull();
  });

  it("a message taken back and sent again at once goes, as a new one", async () => {
    write("look");
    await press();
    act(() => button("Cancel")!.click());
    await press();
    expect(sent).toHaveLength(1);
    await sent[0]!.answer({ state: "cancelled" });
    expect(sent).toHaveLength(2);
    expect(sent[1]!.message.messageId).not.toBe(sent[0]!.message.messageId);
  });

  it("the answer to an older message says nothing about the one on its way", async () => {
    gone = false;
    write("first");
    await press();
    act(() => button("Cancel")!.click());
    await settle();
    write("second");
    await press();
    await sent[0]!.answer({ state: "refused", message: "the chat has ended" });
    expect(line()?.textContent).toContain("Sending…");
    await sent[1]!.answer({ state: "taken" });
    expect(draft()?.text).toBe("");
  });

  it("a tab closed meanwhile gets the text back only when it did not go", async () => {
    write("look", [IMAGE]);
    await press();
    act(() => get().closeChat(ID));
    await sent[0]!.answer({ state: "taken" });
    const reopen = () =>
      act(() => {
        useAgentStore.setState({ chats: { [ID]: createChat(ID, { projectPath: null }) } });
        adoptOwnedNote(ID, NOTE);
      });
    reopen();
    expect(draft()?.text ?? "").toBe("");

    act(() =>
      useAgentStore.setState({
        chats: { [ID]: { ...chat(), ownershipRefused: true } },
        order: [ID],
        activeChatId: ID,
      }),
    );
    await follow();
    write("and this");
    await press();
    act(() => get().closeChat(ID));
    await sent[1]!.answer({ state: "refused", message: "no" });
    reopen();
    expect(draft()?.text).toBe("and this");
  });

  it("Writer's own commands are not sent", async () => {
    write("/reload");
    await press();
    expect(sent).toHaveLength(0);
    expect(line()?.textContent).toContain("do not run in a server's chat");
    expect(draft()?.text).toBe("/reload");
  });
});

describe("the pictures of a server's chat", () => {
  const card = () => (
    <UserTurnCard
      chatId={ID}
      message={{ messageId: "m", text: "look", context: [IMAGE], ts: 0 } as never}
    />
  );
  const img = () => container.querySelector("img");
  const fails = async () => {
    act(() => void img()!.dispatchEvent(new Event("error")));
    await settle();
  };

  it("one this vault has not is asked for from the server, once it is followed", async () => {
    act(() => root.render(card()));
    expect(img()!.src).toContain("asset://");
    await fails();
    expect(target.picture).not.toHaveBeenCalled();
    expect(container.querySelector("[data-agent-image-fallback]")).not.toBeNull();

    await follow();
    await fails();
    expect(target.picture).toHaveBeenCalledWith(ID, IMAGE.path);
    expect(img()!.src).toBe("data:image/png;base64,AAAA");
    // one that is no picture is not asked for again
    await fails();
    expect(target.picture).toHaveBeenCalledTimes(1);
    expect(container.querySelector("[data-agent-image-fallback]")).not.toBeNull();
  });
});
