// The skills feature as a built-in: registers and unregisters cleanly, the manifest matches the code
// and the schemas, its cards come and go with it.
// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));

import { DESKTOP, importsOf, sourceFiles } from "@tests/helpers/import-graph";
import { resolve } from "node:path";
import { createFeatureHost } from "@/lib/features/registry";
import { agentToolCardContributions, toolCardFor } from "@/lib/features/agent-tool-cards";
import { settingsSectionContributions } from "@/lib/features/settings-sections";
import { useFeatureHealth } from "@/stores/feature-health-store";
import { useSettingsStore } from "@/stores/settings-store";
import schema from "@shared/settings.schema.json";
import fragment from "../settings.schema.json";
import manifest from "../feature.json";
import skills from "../web";

const host = createFeatureHost({ onError: () => {} });
const OWNER = "builtin:skills";

beforeEach(() => {
  useSettingsStore.setState({ settings: {} });
  useFeatureHealth.setState({ sessionOff: {}, safeMode: false });
});
afterEach(async () => {
  for (const id of host.list()) await host.unregister(id);
});

const mine = () => ({
  sections: settingsSectionContributions.list().filter((x) => x.owner === OWNER).length,
  cards: agentToolCardContributions.list().filter((x) => x.owner === OWNER).length,
});

describe("registration", () => {
  it("registers its page and cards and removes exactly them on unregister", async () => {
    host.register(skills);
    expect(mine()).toEqual({ sections: 1, cards: 1 });
    await host.unregister("skills");
    expect(mine()).toEqual({ sections: 0, cards: 0 });
    expect(toolCardFor("skill_create")).toBeUndefined();
  });

  it("has a card for each command that waits for the user, and none for the listing", () => {
    host.register(skills);
    for (const c of ["skill_create", "skill_update", "skill_run"]) {
      expect(toolCardFor(c), c).toBeDefined();
    }
    for (const c of ["skill_list", "run_python", "skill_create_x", "mcp__writer__skill_create"]) {
      expect(toolCardFor(c), c).toBeUndefined();
    }
  });
});

describe("manifest contract", () => {
  it("nests under the agent, contributes the cards and has the page's id", () => {
    expect(skills.id).toBe(manifest.id);
    expect(manifest).toMatchObject({
      parent: "agent",
      settingsNamespace: "agent.skills",
    });
    expect(manifest.contributes.agentToolCards).toEqual(
      skills.contributes!.agentToolCards!.map((c) => c.id),
    );
    expect(skills.contributes!.settingsSection!.id).toBe("skills");
  });

  it("has its kill switch in the shared schema and its one setting prefixed in the fragment", () => {
    expect(schema.settings.find((e) => e.key === "features.skills.enabled")).toMatchObject({
      category: "Features",
      default: true,
    });
    expect(fragment.settings.map((s) => s.key)).toEqual(["agent.skills.auto-create"]);
    expect(fragment.settings[0]).toMatchObject({
      type: "enum",
      default: "suggest",
      options: ["suggest", "automatic"],
    });
  });
});

describe("imports", () => {
  it("only the IPC module imports the generated bindings", () => {
    for (const file of sourceFiles(resolve(DESKTOP, "features/skills/web"))) {
      const bindings = importsOf(file).some(
        (i) => i.spec.endsWith("/bindings") || i.spec === "./bindings",
      );
      expect(bindings, file).toBe(file.endsWith("/ipc.ts") ? true : false);
    }
  });
});
