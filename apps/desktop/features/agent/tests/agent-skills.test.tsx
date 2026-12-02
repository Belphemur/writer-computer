// Settings > Agent > Skills: the migration line (only when it removed something) and the
// "shadowed by Writer's skill" rows; the notice text is the same sentence.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { migrationText } from "@/lib/managed-skills";
import { AgentSkills } from "../web/agent-skills";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const skill = (over: Record<string, unknown>) => ({
  name: "writer-python",
  description: "",
  scope: "writer",
  path: "/bundle/skills/writer-python/SKILL.md",
  invoke: "writer:writer-python",
  shadows: [],
  ...over,
});

describe("Settings > Agent > Skills", () => {
  let container: HTMLElement;
  let root: Root;
  const mount = async (migration: number | null, skills: unknown[]) => {
    invokeMock.mockImplementation(async (cmd: string) =>
      cmd === "skills_migration" ? migration : skills,
    );
    await act(async () => {
      root.render(<AgentSkills backendId="claude" />);
    });
    await act(async () => {});
  };

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    invokeMock.mockReset();
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("says what the migration removed, in the notice's words", async () => {
    await mount(3, []);
    expect(container.textContent).toContain(migrationText(3));
    expect(migrationText(3)).toBe(
      "Writer's skills now load in every chat; removed 3 copies from the vault",
    );
    expect(migrationText(1)).toContain("removed 1 copy ");
  });

  it("shows nothing when nothing was removed or shadowed", async () => {
    await mount(0, [skill({})]);
    expect(container.querySelector("[data-agent-skills]")).toBeNull();
    await mount(null, []);
    expect(container.querySelector("[data-agent-skills]")).toBeNull();
  });

  it("lists a vault skill a bundled one stands for", async () => {
    await mount(null, [skill({ shadows: [".claude/skills/writer-python/SKILL.md"] })]);
    const row = container.querySelector("[data-agent-skills-shadowed] li");
    expect(row?.textContent).toBe(
      ".claude/skills/writer-python/SKILL.md shadowed by Writer's skill",
    );
  });
});
