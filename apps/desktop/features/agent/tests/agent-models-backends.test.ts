import { beforeEach, describe, expect, it, vi } from "vite-plus/test";
import {
  backendById,
  claudeModelRow,
  listBackends,
  compareVersions,
  deriveBackendStatus,
  parseVersion,
} from "@features/agent/web/lib/backends";
import type { AgentBinaryInfo, ContextRef } from "@features/agent/web/lib/events";
import {
  DEFAULT_MODEL_ID,
  isValidModelId,
  modelIdToSetting,
  modelSettingToId,
} from "@features/agent/web/lib/model-ids";
import {
  aliasCovers,
  effortFor,
  effortLevelsOf,
  liveModelChoices,
  modelOfId,
  modelRefusal,
  resolveStartModel,
} from "@features/agent/web/lib/live-models";
import {
  loadBackendModels,
  resetBackendModelsForTests,
  settingList,
  stringList,
  withCustomModels,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { useSettingsStore } from "@/stores/settings-store";
import type { AgentBackendDescriptor } from "@features/agent/web/lib/backends";
import { CLAUDE_ROWS } from "./helpers/claude-models";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import MODEL_VECTORS from "@shared/agent-model-vectors.json";

describe("backend registry", () => {
  it("has Claude as the only available backend without a contribution; Codex is coming soon", () => {
    expect(
      listBackends()
        .filter((b) => b.status === "available")
        .map((b) => b.id),
    ).toEqual(["claude"]);
    expect(listBackends().map((b) => b.id)).toEqual(["claude", "codex"]);
    for (const b of listBackends().filter((b) => b.status === "coming-soon")) {
      expect(b.detect).toBeUndefined();
    }
    expect(backendById("claude")?.minVersion).toBe("2.1.325");
  });

  it("parses and compares versions", () => {
    expect(parseVersion("2.1.325 (Claude Code)")).toEqual([2, 1, 325]);
    expect(parseVersion("nope")).toBeNull();
    expect(compareVersions([2, 1, 324], [2, 1, 325])).toBe(-1);
    expect(compareVersions([2, 2, 0], [2, 1, 325])).toBe(1);
    expect(compareVersions([2, 1, 325], [2, 1, 325])).toBe(0);
  });

  it("derives the badge", () => {
    const claude = backendById("claude")!;
    // The wire always carries every field of `AgentBinaryInfo`; a probe says only what it varies.
    const info = (over: Partial<AgentBinaryInfo>): AgentBinaryInfo => ({
      found: true,
      path: "/c",
      version: "2.1.325 (Claude Code)",
      source: "path",
      searched: [],
      authenticated: null,
      account: null,
      supported: null,
      minVersion: null,
      ...over,
    });
    const found = info({});
    expect(deriveBackendStatus(claude, null, null).kind).toBe("checking");
    expect(deriveBackendStatus(claude, null, "boom")).toEqual({ kind: "error", message: "boom" });
    expect(
      deriveBackendStatus(
        claude,
        info({ found: false, path: null, version: null, source: null }),
        null,
      ).kind,
    ).toBe("not-found");
    expect(deriveBackendStatus(claude, found, null).kind).toBe("ready");
    expect(deriveBackendStatus(claude, { ...found, version: "2.1.300" }, null).kind).toBe(
      "unsupported-version",
    );
    // the card shows the version the backend reported, suffix and all
    expect(
      deriveBackendStatus(claude, { ...found, version: "2.1.300-beta.1", supported: false }, null),
    ).toMatchObject({ kind: "unsupported-version", version: "2.1.300-beta.1" });
    // the backend says whether its minimum is enforced; absent means advice
    const old = { ...found, version: "2.1.300" };
    expect(deriveBackendStatus(claude, old, null)).toMatchObject({ enforced: false });
    expect(deriveBackendStatus(claude, { ...old, minEnforced: true }, null)).toMatchObject({
      enforced: true,
    });
    expect(deriveBackendStatus(claude, { ...found, authenticated: false }, null).kind).toBe(
      "needs-sign-in",
    );
    expect(deriveBackendStatus(claude, { ...found, version: null }, null).kind).toBe("ready");
    // unknown sign-in state (null) is never "needs sign-in"; only an explicit false is
    expect(deriveBackendStatus(claude, { ...found, authenticated: null }, null).kind).toBe("ready");
    expect(
      deriveBackendStatus(
        claude,
        { ...found, authenticated: true, account: "claude.ai, pro" },
        null,
      ).kind,
    ).toBe("ready");
  });
});

const LIST = CLAUDE_ROWS.map(claudeModelRow);

describe("Claude's models come from the CLI, not from a catalog", () => {
  it("is a live backend whose blank model is its own default", () => {
    const claude = backendById("claude")!;
    expect(claude.modelsSource).toBe("live");
    expect(claude.blankModel).toBe("backend-default");
    expect(claude.keys.disabledModels).toBe("agent.claude.disabled-models");
    expect(claude.keys.customModels).toBe("agent.claude.custom-models");
  });

  it("keeps no list in the schema: on unless switched off, and no allowlist", () => {
    for (const key of ["agent.claude.disabled-models", "agent.claude.custom-models"]) {
      expect(SETTINGS_SCHEMA.find((d) => d.key === key)?.default, key).toEqual([]);
    }
    expect(SETTINGS_SCHEMA.find((d) => d.key === "agent.enabled-models")).toBeUndefined();
  });

  it("validates ids like the Rust side", () => {
    for (const ok of ["opus", "claude-sonnet-5-5", "my-org/model:1", "m[1m]"])
      expect(isValidModelId(ok), ok).toBe(true);
    for (const bad of ["", "-x", "a b", "a;b", "$(x)"])
      expect(isValidModelId(bad), bad).toBe(false);
  });

  it("maps the setting to ids and back", () => {
    expect(modelSettingToId("")).toBe("default");
    expect(modelSettingToId("opus")).toBe("opus");
    expect(modelIdToSetting("default")).toBe("");
    expect(modelIdToSetting("opus")).toBe("opus");
  });

  it("maps a CLI row: the effort levels it names, none when it does not say it takes effort", () => {
    const [def, , , , , old] = LIST;
    expect(def).toMatchObject({
      id: "default",
      label: "Default (recommended)",
      resolvesTo: "claude-fable-5-2",
      variants: ["low", "medium", "high", "xhigh"],
    });
    expect(old).toMatchObject({ id: "claude-haiku-4-5-20251001", variants: [] });
    // says it takes effort without naming levels: every level Writer offers
    expect(
      claudeModelRow({ id: "m", label: "M", supportsEffort: true, effortLevels: [] }).variants,
    ).toEqual(["low", "medium", "high", "xhigh", "max"]);
  });

  it("an alias covers the id it resolves to, never a name that merely contains it", () => {
    expect(aliasCovers(LIST, "opus", "claude-opus-5-5")).toBe(true);
    expect(aliasCovers(LIST, "opus", "claude-opus-5-5[1m]")).toBe(true);
    expect(aliasCovers(LIST, "opus", "claude-opus-4-1")).toBe(false);
    expect(aliasCovers(LIST, "haiku", "claude-haiku-4-5-20251001")).toBe(false);
    expect(aliasCovers(LIST, "claude-x", "claude-x")).toBe(true);
    expect(aliasCovers([], "opus", "claude-opus-5-5")).toBe(false);
    expect(modelOfId(LIST, "claude-fable-5-2")?.id).toBe("fable"); // not the default row
    expect(modelOfId(LIST, "opus")?.id).toBe("opus");
    expect(modelOfId(LIST, "nope")).toBeUndefined();
  });

  it("finds the model a name asks for as the Rust side does", () => {
    const models = MODEL_VECTORS.models.map(
      (m) => ({ id: m.id, resolvesTo: m.resolvesTo }) as BackendModel,
    );
    for (const { name, model } of MODEL_VECTORS.cases)
      expect(modelOfId(models, name)?.id ?? null, name).toBe(model);
  });

  it("knows the levels of a listed model and says nothing of an unlisted one", () => {
    expect(effortLevelsOf(LIST, "opus")).toEqual(["low", "medium", "high", "xhigh"]);
    expect(effortLevelsOf(LIST, "claude-haiku-4-5-20251001")).toEqual([]);
    expect(effortLevelsOf(LIST, "some-custom")).toBeNull();
  });

  it("adds the names the user typed after the list, once, never twice a listed one", () => {
    const all = withCustomModels(LIST, ["my-org/x", "opus", "my-org/x"]);
    expect(all.slice(LIST.length).map((m) => [m.id, m.custom])).toEqual([["my-org/x", true]]);
  });

  it("offers the models that are on, the default described by its own row", () => {
    const choices = liveModelChoices(LIST, ["opus"], { ownDefault: true });
    expect(choices.map((c) => [c.id, c.value])).toEqual([
      ["default", null],
      ["sonnet", "sonnet"],
      ["fable", "fable"],
      ["haiku", "haiku"],
      ["claude-haiku-4-5-20251001", "claude-haiku-4-5-20251001"],
    ]);
    expect(choices[0]).toMatchObject({
      label: "Default (recommended)",
      supportsEffort: true,
      efforts: ["low", "medium", "high", "xhigh"],
    });
    expect(choices.at(-1)).toMatchObject({ supportsEffort: false, efforts: [] });
  });

  it("a model nothing switched off is on: a new one needs no visit to Settings", () => {
    const newer: BackendModel = { id: "future", label: "Future 6", variants: [], available: true };
    expect(liveModelChoices([...LIST, newer], [], { ownDefault: true }).map((c) => c.id)).toContain(
      "future",
    );
  });

  it("keeps the chat's own model listed when it is switched off, and says so", () => {
    const choices = liveModelChoices(LIST, ["opus"], { ownDefault: true, currentModel: "opus" });
    expect(choices.find((c) => c.id === "opus")?.off).toBe(true);
  });

  it("names a model the chat runs by the alias that resolves to it, with that alias's mark", () => {
    const run = (disabled: string[]) =>
      liveModelChoices(LIST, disabled, {
        ownDefault: true,
        currentModel: "claude-sonnet-5-5",
      }).find((c) => c.id === "claude-sonnet-5-5")!;
    expect(run([])).toMatchObject({ label: "Sonnet 5.5", value: "claude-sonnet-5-5" });
    expect(run([]).off).toBeUndefined();
    expect(run(["sonnet"]).off).toBe(true);
  });

  it("without a list only Default, the custom names and the chat's model are offered", () => {
    const custom = withCustomModels([], ["my-org/x"]);
    const choices = liveModelChoices(custom, [], { ownDefault: true, currentModel: "opus" });
    expect(choices.map((c) => c.id)).toEqual(["default", "my-org/x", "opus"]);
    // not described: any effort may be tried
    expect(choices[0]).toMatchObject({ label: "Default", supportsEffort: true });
    expect(choices[0]!.efforts).toBeUndefined();
    expect(choices[2]).toMatchObject({ supportsEffort: true });
  });

  it("a start never waits on the list: blank passes as is, a chosen model as chosen", async () => {
    const claude = backendById("claude")!;
    expect(await resolveStartModel(claude, { model: null, effort: "high" })).toEqual({
      model: null,
      effort: "high",
    });
    expect(await resolveStartModel(claude, { model: "opus", effort: null })).toEqual({
      model: "opus",
      effort: null,
    });
    expect(DEFAULT_MODEL_ID).toBe("default");
  });
});

describe("a model that reads no such file", () => {
  const models = MODEL_VECTORS.reads.models.map((m) =>
    claudeModelRow({ ...m, supportsEffort: false, effortLevels: [] }),
  );

  it("refuses on a no alone, as the Rust side does", () => {
    for (const { running, kinds, refused } of MODEL_VECTORS.reads.cases) {
      const refs = kinds.map((kind) => ({ kind, path: "a" }) as ContextRef);
      expect(modelRefusal(models, running, refs), String(running)).toBe(refused);
    }
    expect(modelRefusal(models, "a/words", [{ kind: "note", path: "a.md" }])).toBeNull();
    expect(modelRefusal([], "a/words", [{ kind: "image", path: "a.png" }])).toBeNull();
  });
});

describe("the one list reader", () => {
  it("reads a list as it comes from the settings layer, one entry or none included", () => {
    expect(stringList(["haiku"])).toEqual(["haiku"]);
    expect(stringList([])).toEqual([]);
    expect(stringList(["a", "", "  ", "b"])).toEqual(["a", "b"]);
    expect(stringList(["a", 1, null, "b"])).toEqual(["a", "b"]);
    // Rust gives every list setting as a list: anything else is no list, never a guessed split
    expect(stringList("haiku")).toEqual([]);
    expect(stringList("a\nb")).toEqual([]);
    expect(stringList(undefined)).toEqual([]);
    expect(
      settingList({ "agent.claude.disabled-models": ["haiku"] }, "agent.claude.disabled-models"),
    ).toEqual(["haiku"]);
    expect(settingList({}, undefined)).toEqual([]);
  });
});

describe("the effort a start sends", () => {
  const LIST = CLAUDE_ROWS.map(claudeModelRow);
  const claude = () => backendById("claude")!;

  beforeEach(() => resetBackendModelsForTests());

  it("keeps a level the model lists, and drops one it does not (Settings shows the same)", () => {
    // the default row and opus list low..xhigh: `max` is not one of them
    expect(effortFor(LIST, "default", "xhigh")).toBe("xhigh");
    expect(effortFor(LIST, "default", "max")).toBeNull();
    expect(effortFor(LIST, "opus", "max")).toBeNull();
    expect(effortFor(LIST, "opus", "high")).toBe("high");
    // a model with no effort takes none
    expect(effortFor(LIST, "claude-haiku-4-5-20251001", "high")).toBeNull();
    // no level asked, or a name the list does not describe (any is tried)
    expect(effortFor(LIST, "opus", null)).toBeNull();
    expect(effortFor(LIST, "my-model", "max")).toBe("max");
    // a full id the CLI reported (a restored chat) has the limits of the alias that resolves to it
    expect(effortFor(LIST, "claude-opus-5-5", "max")).toBeNull();
    expect(effortFor(LIST, "claude-opus-5-5[1m]", "high")).toBe("high");
    expect(effortFor([], "opus", "max")).toBe("max");
  });

  it("a start drops an effort the known list excludes, with no wait on the list", async () => {
    // nothing known yet: as is
    expect(await resolveStartModel(claude(), { model: "opus", effort: "max" })).toEqual({
      model: "opus",
      effort: "max",
    });
    await loadBackendModels({ backendId: "claude", models: async () => LIST });
    expect(await resolveStartModel(claude(), { model: "opus", effort: "max" })).toEqual({
      model: "opus",
      effort: null,
    });
    expect(await resolveStartModel(claude(), { model: null, effort: "max" })).toEqual({
      model: null,
      effort: null,
    });
    expect(await resolveStartModel(claude(), { model: null, effort: "xhigh" })).toEqual({
      model: null,
      effort: "xhigh",
    });
    expect(
      await resolveStartModel(claude(), { model: "claude-haiku-4-5-20251001", effort: "high" }),
    ).toEqual({ model: "claude-haiku-4-5-20251001", effort: null });
    expect(await resolveStartModel(claude(), { model: "my-model", effort: "max" })).toEqual({
      model: "my-model",
      effort: "max",
    });
  });
});

describe("a start after a failed chip load", () => {
  beforeEach(() => {
    resetBackendModelsForTests();
    useSettingsStore.setState({ settings: {} } as never);
  });

  it("asks the backend again instead of failing with the chip's memo", async () => {
    const answers = [
      new Error("the server was not up"),
      [{ id: "m1", label: "M1", variants: [], available: true }],
    ];
    const models = vi.fn(async () => {
      const next = answers.shift()!;
      if (next instanceof Error) throw next;
      return next as BackendModel[];
    });
    const backend = {
      id: "x",
      label: "X",
      modelsSource: "live",
      blankModel: "first-listed",
      keys: { binaryPath: "", model: "", effort: "", tiers: {} },
      models,
    } as unknown as AgentBackendDescriptor;
    // the chip's load fails, and the next passive reader is told the same for a while
    await expect(loadBackendModels({ backendId: "x", models })).rejects.toThrow("not up");
    await expect(loadBackendModels({ backendId: "x", models })).rejects.toThrow("not up");
    expect(models).toHaveBeenCalledTimes(1);
    // a start must have its answer: it asks again
    expect(await resolveStartModel(backend, { model: null, effort: null })).toEqual({
      model: "m1",
      effort: null,
    });
    expect(models).toHaveBeenCalledTimes(2);
  });
});
