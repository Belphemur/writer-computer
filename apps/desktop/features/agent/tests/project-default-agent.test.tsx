// @vitest-environment jsdom
// A project's default agent (ADR 2026-12-25): the project settings select writes
// writer-project-agent through the existing partial update, and new chats in the project pre-fill
// the backend from it (explicit pick > project key > agent.default-backend > Claude).
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn(async () => true), open: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));

import { agentBackendContributions } from "@/lib/features/agent-backends";
import { ProjectHome } from "@features/agent/web/components/project-home";
import {
  projectClient,
  type ProjectClient,
  type ProjectDetail,
} from "@features/agent/web/lib/project-client";
import {
  resetBackendUsabilityForTests,
  resolveNewChatBackend,
  useBackendUsability,
} from "@features/agent/web/stores/backend-usability";
import { listBackends } from "@features/agent/web/lib/backends";
import {
  configureAgentRuntimeForTests,
  reresolveUntouchedChats,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { useProjectsStore } from "@features/agent/web/stores/projects-store";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { FIXTURE_ID, fixtureBackend, registerFixtureBackend } from "./helpers/fixture-backend";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const detail = (over: Partial<ProjectDetail> = {}): ProjectDetail => ({
  path: "Projects/Acme",
  id: "p1",
  name: "Acme",
  description: "Client work",
  createdAt: 1,
  lastUsedAt: 1,
  archivedAt: null,
  inclusions: [],
  exclusions: [],
  hasAgentsMd: true,
  hasClaudeMd: false,
  unsupported: [],
  webUrls: [],
  youtubeUrls: [],
  agentMode: null,
  projectAgent: null,
  icon: null,
  color: null,
  warnings: [],
  ...over,
});

function client(over: Partial<ProjectClient> = {}): ProjectClient {
  return {
    list: vi.fn(async () => []),
    read: vi.fn(async () => detail()),
    create: vi.fn(),
    make: vi.fn(async () => detail()),
    update: vi.fn(async () => detail()),
    archive: vi.fn(async () => detail()),
    archiveDestination: vi.fn(async () => null),
    inspectFolder: vi.fn(),
    manifest: vi.fn(async () => ({
      manifest: {
        entries: [],
        more: 0,
        exclusions: [],
        unsupported: [],
        webUrls: [],
        youtubeUrls: [],
      },
      text: "",
    })),
    ...over,
  } as ProjectClient;
}

let container: HTMLElement;
let root: Root;
const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))));
const q = (sel: string) => document.querySelector<HTMLElement>(sel);

describe("project default agent settings", () => {
  let unregister: () => void;
  beforeEach(() => {
    unregister = registerFixtureBackend();
    resetBackendUsabilityForTests();
    useWorkspaceStore.setState({ root: "/vault" });
    useProjectsStore.setState({
      projects: [detail()],
      archived: [],
      folderPaths: new Map(),
      loadedRoot: "/vault",
    });
    useBackendUsability.setState({ usable: { claude: true, [FIXTURE_ID]: true } });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    unregister();
    vi.restoreAllMocks();
  });

  it("lists usable backends with Default first and saves through the partial update", async () => {
    const update = vi
      .spyOn(projectClient, "update")
      .mockResolvedValue(detail({ projectAgent: FIXTURE_ID }));
    await act(async () =>
      root.render(<ProjectHome projectPath="Projects/Acme" client={client()} />),
    );
    await flush();
    expect(container.textContent).toContain("Default agent");
    const trigger = q("[data-dropdown-trigger='Default agent']")!;
    expect(trigger.getAttribute("aria-label")).toBe("Default agent: Default");
    await act(async () => trigger.click());
    const values = [...document.querySelectorAll<HTMLElement>("[data-dropdown-option]")].map(
      (o) => o.dataset.dropdownOption,
    );
    expect(values).toEqual(["", "claude", FIXTURE_ID]);
    await act(async () => q(`[data-dropdown-option='${FIXTURE_ID}']`)!.click());
    await flush();
    expect(update).toHaveBeenCalledWith("Projects/Acme", { projectAgent: FIXTURE_ID });
    expect(useProjectsStore.getState().projects[0]!.projectAgent).toBe(FIXTURE_ID);
    expect(q("[data-dropdown-trigger='Default agent']")!.getAttribute("aria-label")).toBe(
      "Default agent: Fixture",
    );
  });

  it("saves Default as an empty value that removes the key", async () => {
    useProjectsStore.setState({ projects: [detail({ projectAgent: FIXTURE_ID })] });
    const update = vi.spyOn(projectClient, "update").mockResolvedValue(detail());
    const c = client({ read: vi.fn(async () => detail({ projectAgent: FIXTURE_ID })) });
    await act(async () => root.render(<ProjectHome projectPath="Projects/Acme" client={c} />));
    await flush();
    await act(async () => q("[data-dropdown-trigger='Default agent']")!.click());
    await act(async () => q("[data-dropdown-option='']")!.click());
    await flush();
    expect(update).toHaveBeenCalledWith("Projects/Acme", { projectAgent: "" });
  });

  it("shows a stale project agent warning on the project page", async () => {
    const warning = "writer-project-agent is not a registered agent backend";
    const c = client({ read: vi.fn(async () => detail({ warnings: [warning] })) });
    await act(async () => root.render(<ProjectHome projectPath="Projects/Acme" client={c} />));
    await flush();
    expect(q("[data-project-warning]")?.textContent).toBe(warning);
  });
});

describe("project default agent resolution", () => {
  let unregister: () => void;
  const get = () => useAgentStore.getState();

  beforeEach(() => {
    configureAgentRuntimeForTests(
      createMockAgentClient({ goldens: goldens as unknown as Goldens }),
    );
    resetBackendUsabilityForTests();
    useSettingsStore.setState({ settings: {} });
    useAgentStore.setState(useAgentStore.getInitialState(), true);
    useProjectsStore.setState({ projects: [], archived: [], loadedRoot: null });
    useWorkspaceStore.setState({ root: "/vault" });
    unregister = registerFixtureBackend({ backendId: "opencode", label: "OpenCode" });
  });
  afterEach(() => {
    unregister();
    vi.restoreAllMocks();
  });

  it("a new chat in a project starts on its writer-project-agent while the global default stays Claude", () => {
    useProjectsStore.setState({
      projects: [detail({ projectAgent: "opencode" })],
      archived: [],
      loadedRoot: "/vault",
    });
    useBackendUsability.setState({ usable: { claude: true, opencode: true } });
    useSettingsStore.setState({ settings: { "agent.default-backend": "claude" } });
    const id = get().newChat("Projects/Acme");
    expect(get().chats[id]!.backendId).toBe("opencode");
    expect(get().notes[id]!.meta.backend).toBe("opencode");
    expect(useSettingsStore.getState().settings["agent.default-backend"]).toBe("claude");
  });

  it("an explicit composer pick overrides the project key", () => {
    useProjectsStore.setState({
      projects: [detail({ projectAgent: "opencode" })],
      archived: [],
      loadedRoot: "/vault",
    });
    useBackendUsability.setState({ usable: { claude: true, opencode: true } });
    useSettingsStore.setState({ settings: { "agent.default-backend": "claude" } });
    const id = get().newChat("Projects/Acme");
    get().setChatBackend(id, "claude");
    expect(get().chats[id]!.backendId).toBe("claude");
    expect(get().notes[id]!.meta.backend).toBe("claude");
  });

  it("changing the global default does not override a valid project key", () => {
    const unregisterOther = agentBackendContributions.add("fixture-other.backend", {
      ...fixtureBackend({ backendId: "other", label: "Other" }),
      owner: "builtin:fixture-other",
    });
    try {
      useProjectsStore.setState({
        projects: [detail({ projectAgent: "opencode" })],
        archived: [],
        loadedRoot: "/vault",
      });
      useBackendUsability.setState({ usable: { claude: true, opencode: true, other: true } });
      useSettingsStore.setState({ settings: { "agent.default-backend": "other" } });
      const id = get().newChat("Projects/Acme");
      expect(get().chats[id]!.backendId).toBe("opencode");
      useSettingsStore.setState({ settings: { "agent.default-backend": "claude" } });
      reresolveUntouchedChats();
      expect(get().chats[id]!.backendId).toBe("opencode");
    } finally {
      unregisterOther();
    }
  });

  it("an unknown project key falls back to the global default", () => {
    useProjectsStore.setState({
      projects: [detail({ projectAgent: "stale-backend" })],
      archived: [],
      loadedRoot: "/vault",
    });
    useBackendUsability.setState({ usable: { claude: true, opencode: true } });
    useSettingsStore.setState({ settings: { "agent.default-backend": "opencode" } });
    const id = get().newChat("Projects/Acme");
    expect(get().chats[id]!.backendId).toBe("opencode");
    const backends = listBackends();
    expect(resolveNewChatBackend(null, "stale-backend", "claude", backends, { claude: true })).toBe(
      "claude",
    );
  });

  it("an untouched chat follows the project's agent when the project list loads later, a picked one does not", () => {
    useBackendUsability.setState({ usable: { claude: true, opencode: true } });
    useSettingsStore.setState({ settings: { "agent.default-backend": "claude" } });
    const id = get().newChat("Projects/Acme");
    const picked = get().newChat("Projects/Acme", "claude");
    expect(get().chats[id]!.backendId).toBe("claude");
    useProjectsStore.setState({
      projects: [detail({ projectAgent: "opencode" })],
      archived: [],
      loadedRoot: "/vault",
    });
    expect(get().chats[id]!.backendId).toBe("opencode");
    expect(get().chats[picked]!.backendId).toBe("claude");
  });

  it("retargeting an untouched chat to a project applies that project's key", () => {
    useProjectsStore.setState({
      projects: [detail({ projectAgent: "opencode" })],
      archived: [],
      loadedRoot: "/vault",
    });
    useBackendUsability.setState({ usable: { claude: true, opencode: true } });
    useSettingsStore.setState({ settings: { "agent.default-backend": "claude" } });
    const id = get().newChat(null);
    expect(get().chats[id]!.backendId).toBe("claude");
    expect(get().retargetUnstartedChat(id, "Projects/Acme")).toBe(true);
    expect(get().chats[id]!.projectPath).toBe("Projects/Acme");
    expect(get().chats[id]!.backendId).toBe("opencode");
    expect(get().notes[id]!.meta.backend).toBe("opencode");
  });
});
