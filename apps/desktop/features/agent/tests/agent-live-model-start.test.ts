// @vitest-environment jsdom
// One model resolver for the chip, Settings and the start: a blank model of a live backend is the
// first available model that is not switched off, resolved BEFORE the start and always passed with
// its effort; nothing available means an error and no start.
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));

import { resetBackendModelsForTests, resolveModel } from "@/lib/features/agent-backends";
import { backendById } from "@features/agent/web/lib/backends";
import { resolveStartModel } from "@features/agent/web/lib/live-models";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useSettingsStore } from "@/stores/settings-store";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import {
  FIXTURE_ID,
  FIXTURE_KEYS,
  FIXTURE_MODELS,
  registerFixtureBackend,
} from "./helpers/fixture-backend";

const get = () => useAgentStore.getState();

describe("resolving the model of a live backend", () => {
  let unregister: () => void;
  beforeEach(() => {
    resetBackendModelsForTests();
    unregister?.();
    unregister = registerFixtureBackend();
    useSettingsStore.setState({ settings: {} });
  });

  it("resolveModel: blank is the first enabled one, an explicit model is itself", () => {
    expect(resolveModel(FIXTURE_MODELS, [], null)?.id).toBe("acme/big");
    expect(resolveModel(FIXTURE_MODELS, ["acme/big"], null)?.id).toBe("acme/plain");
    expect(resolveModel(FIXTURE_MODELS, ["acme/big"], "acme/big")?.id).toBe("acme/big");
    expect(resolveModel(FIXTURE_MODELS, [], "x/unknown")).toBeNull();
    expect(
      resolveModel(
        FIXTURE_MODELS.filter((m) => !m.available),
        [],
        null,
      ),
    ).toBeNull();
  });

  it("blank resolves to the first enabled model and keeps an effort that model takes", async () => {
    const b = backendById(FIXTURE_ID)!;
    expect(await resolveStartModel(b, { model: null, effort: "high" })).toEqual({
      model: "acme/big",
      effort: "high",
    });
    // `none` is a variant but not an effort Writer selects; a model without it drops the choice
    expect(await resolveStartModel(b, { model: null, effort: "max" })).toEqual({
      model: "acme/big",
      effort: null,
    });
  });

  it("skips a switched-off first model", async () => {
    useSettingsStore.setState({ settings: { [FIXTURE_KEYS.disabledModels]: ["acme/big"] } });
    const out = await resolveStartModel(backendById(FIXTURE_ID)!, { model: null, effort: "high" });
    expect(out).toEqual({ model: "acme/plain", effort: null });
  });

  it("a switched-off provider is skipped for a blank model and refuses an explicit one", async () => {
    const zed = {
      id: "zed/one",
      label: "One",
      provider: "Zed",
      providerId: "zed",
      variants: [],
      available: true,
    };
    unregister();
    unregister = registerFixtureBackend({ models: async () => [...FIXTURE_MODELS, zed] });
    useSettingsStore.setState({ settings: { [FIXTURE_KEYS.disabledProviders]: ["acme"] } });
    const b = backendById(FIXTURE_ID)!;
    expect(await resolveStartModel(b, { model: null, effort: "high" })).toEqual({
      model: "zed/one",
      effort: null,
    });
    await expect(resolveStartModel(b, { model: "acme/plain", effort: null })).rejects.toThrow(
      /provider of acme\/plain is switched off/,
    );
    expect(await resolveStartModel(b, { model: "zed/one", effort: null })).toEqual({
      model: "zed/one",
      effort: null,
    });
  });

  it("an explicit model is passed as it is, without asking the list", async () => {
    const models = vi.fn(async () => FIXTURE_MODELS);
    unregister();
    unregister = registerFixtureBackend({ models });
    const out = await resolveStartModel(backendById(FIXTURE_ID)!, { model: "x/y", effort: "low" });
    expect(out).toEqual({ model: "x/y", effort: "low" });
    expect(models).not.toHaveBeenCalled();
  });

  it("nothing available: it throws", async () => {
    unregister();
    unregister = registerFixtureBackend({
      models: async () => FIXTURE_MODELS.map((m) => ({ ...m, available: false })),
    });
    await expect(
      resolveStartModel(backendById(FIXTURE_ID)!, { model: null, effort: null }),
    ).rejects.toThrow(/No Fixture model is available/);
  });

  describe("switching a running chat to Agent default", () => {
    let setModel: ReturnType<typeof vi.fn>;
    let start: ReturnType<typeof vi.fn>;
    let mock: ReturnType<typeof createMockAgentClient>;
    beforeEach(() => {
      mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
      setModel = vi.fn(async () => {});
      start = vi.fn(mock.start);
      configureAgentRuntimeForTests({ ...mock, setModel, start } as typeof mock);
      useAgentStore.setState(useAgentStore.getInitialState(), true);
      useSettingsStore.setState({ settings: { [FIXTURE_KEYS.effort]: "low" } });
      get().newChat();
      get().setChatBackend(get().activeChatId!, FIXTURE_ID);
    });

    it("resolves Agent default live to Writer's first enabled model, the same model the next start picks", async () => {
      const id = get().activeChatId!;
      await get().sendMessage("hi");
      await mock.idle(id);
      expect(get().chats[id]!.session).not.toBeNull();
      await get().setChatModel("acme/plain", null);
      expect(setModel).toHaveBeenLastCalledWith({
        chatId: id,
        model: "acme/plain",
        effort: null,
      });
      setModel.mockClear();
      await get().setChatModel(null, "high");
      // not null and not OpenCode's own server default: the one resolver, as for a start
      expect(setModel).toHaveBeenCalledWith({ chatId: id, model: "acme/big", effort: "high" });
      // what the composer checks a picture against
      expect(get().chats[id]!.session!.model).toBe("acme/big");
      // a restart or resumed send resolves the same selection to the same model
      useAgentStore.setState((s) => ({
        chats: {
          ...s.chats,
          [id]: { ...s.chats[id]!, session: null, state: "ended" },
        },
      }));
      start.mockClear();
      await get().sendMessage("restarted");
      await mock.idle(id);
      const req = start.mock.calls.at(-1)![0] as {
        settings: { model: string; effort: string };
      };
      expect(req.settings).toMatchObject({ model: "acme/big", effort: "high" });
    });

    it("a send waits for the live model resolution and application before it prompts", async () => {
      const id = get().activeChatId!;
      await get().sendMessage("hi");
      await mock.idle(id);
      let release!: () => void;
      const gate = new Promise<typeof FIXTURE_MODELS>((r) => {
        release = () => r(FIXTURE_MODELS);
      });
      unregister();
      unregister = registerFixtureBackend({ models: async () => await gate });
      resetBackendModelsForTests();
      const order: string[] = [];
      const liveSetModel = vi.fn(async () => {
        order.push("setModel");
      });
      const realSend = mock.send;
      const send = vi.spyOn(mock, "send").mockImplementation(async (a) => {
        order.push("send");
        return realSend(a);
      });
      configureAgentRuntimeForTests({
        ...mock,
        start,
        setModel: liveSetModel,
        send,
      } as typeof mock);
      const selecting = get().setChatModel(null, "high");
      await new Promise((r) => setTimeout(r, 0));
      const sending = get().sendMessage("next");
      await new Promise((r) => setTimeout(r, 0));
      expect(order).toEqual([]);
      release();
      await selecting;
      await sending;
      await mock.idle(id);
      expect(order).toEqual(["setModel", "send"]);
    });

    it("skips Writer's switched-off models and providers when resolving Agent default live", async () => {
      const zed = {
        id: "zed/one",
        label: "One",
        provider: "Zed",
        providerId: "zed",
        variants: [],
        available: true,
      };
      unregister();
      unregister = registerFixtureBackend({ models: async () => [...FIXTURE_MODELS, zed] });
      resetBackendModelsForTests();
      useSettingsStore.setState({
        settings: {
          [FIXTURE_KEYS.effort]: "low",
          [FIXTURE_KEYS.disabledProviders]: ["acme"],
        },
      });
      const id = get().activeChatId!;
      await get().sendMessage("hi");
      await mock.idle(id);
      setModel.mockClear();
      await get().setChatModel(null, "high");
      expect(setModel).toHaveBeenCalledWith({ chatId: id, model: "zed/one", effort: null });

      // a switched-off model is never applied live either
      useSettingsStore.setState({
        settings: {
          [FIXTURE_KEYS.effort]: "low",
          [FIXTURE_KEYS.disabledModels]: ["acme/big"],
        },
      });
      setModel.mockClear();
      await get().setChatModel("acme/big", null);
      expect(setModel).not.toHaveBeenCalled();
      expect(get().chats[id]!.error?.message).toBe(
        "The model acme/big is switched off in Settings > Agent > Fixture",
      );
    });
  });

  describe("at the start of a chat", () => {
    let start: ReturnType<typeof vi.fn>;
    let mock: ReturnType<typeof createMockAgentClient>;
    beforeEach(() => {
      mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
      start = vi.fn(mock.start);
      configureAgentRuntimeForTests({ ...mock, start } as typeof mock);
      useAgentStore.setState(useAgentStore.getInitialState(), true);
      useSettingsStore.setState({ settings: { [FIXTURE_KEYS.effort]: "low" } });
      get().newChat();
      get().setChatBackend(get().activeChatId!, FIXTURE_ID);
    });

    it("passes the resolved model and its effort", async () => {
      const id = get().activeChatId!;
      await get().sendMessage("hi");
      await mock.idle(id);
      const req = start.mock.calls[0]![0] as {
        backend: string;
        settings: { model: string; effort: string };
      };
      expect(req.backend).toBe(FIXTURE_ID);
      expect(req.settings).toMatchObject({ model: "acme/big", effort: "low" });
    });

    it("refuses a switched-off model of the chat note, and says so", async () => {
      useSettingsStore.setState({ settings: { [FIXTURE_KEYS.disabledModels]: ["acme/big"] } });
      const id = get().activeChatId!;
      // what a chat note restored: the chat's own model
      useAgentStore.setState((s) => ({
        chatModels: { ...s.chatModels, [id]: { model: "acme/big#high", effort: null } },
      }));
      await get().sendMessage("hi");
      expect(start).not.toHaveBeenCalled();
      expect(get().chats[id]!.error?.message).toBe(
        "The model acme/big is switched off in Settings > Agent > Fixture",
      );
    });

    it("refuses a switched-off model of the settings, and says so", async () => {
      useSettingsStore.setState({
        settings: { [FIXTURE_KEYS.model]: "acme/big", [FIXTURE_KEYS.disabledModels]: ["acme/big"] },
      });
      const id = get().activeChatId!;
      await get().sendMessage("hi");
      expect(start).not.toHaveBeenCalled();
      expect(get().chats[id]!.error?.message).toMatch(/acme\/big is switched off/);
    });

    it("makes no start and shows the error when no model is available", async () => {
      unregister();
      unregister = registerFixtureBackend({ models: async () => [] });
      resetBackendModelsForTests();
      const id = get().activeChatId!;
      await get().sendMessage("hi");
      expect(start).not.toHaveBeenCalled();
      expect(get().chats[id]!.error?.message).toMatch(/model is available/);
    });
  });

  describe("after a refused resume", () => {
    let start: ReturnType<typeof vi.fn>;
    let setModel: ReturnType<typeof vi.fn>;
    let mock: ReturnType<typeof createMockAgentClient>;
    beforeEach(() => {
      mock = createMockAgentClient({ goldens: goldens as unknown as Goldens });
      start = vi.fn(mock.start);
      setModel = vi.fn(async () => {});
      configureAgentRuntimeForTests({ ...mock, start, setModel } as typeof mock);
      useAgentStore.setState(useAgentStore.getInitialState(), true);
      useSettingsStore.setState({ settings: { [FIXTURE_KEYS.effort]: "low" } });
      get().newChat();
      get().setChatBackend(get().activeChatId!, FIXTURE_ID);
    });

    it("a new chip model reaches the retry start after the failed resume", async () => {
      const id = get().activeChatId!;
      // a reopened chat whose resume failed before announcing a session
      useAgentStore.setState((s) => ({
        chats: {
          ...s.chats,
          [id]: {
            ...s.chats[id]!,
            session: null,
            resumeSessionId: "ses_refused",
            state: "error",
          },
        },
      }));
      await get().setChatModel("acme/plain", null);
      expect(setModel).not.toHaveBeenCalled();
      await get().sendMessage("hi");
      await mock.idle(id);
      expect(start).toHaveBeenCalledTimes(1);
      expect(start.mock.calls[0]![0]).toMatchObject({
        chatId: id,
        resumeSessionId: "ses_refused",
        settings: { model: "acme/plain", effort: null },
      });
    });
  });
});
