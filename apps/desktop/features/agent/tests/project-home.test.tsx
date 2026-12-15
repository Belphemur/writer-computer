// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-store", () => ({
  load: vi.fn(async () => ({ get: async () => undefined, set: async () => {} })),
}));
const opened = vi.hoisted(() => [] as string[]);
vi.mock("@/hooks/editor-api", () => ({
  openFileFromLink: vi.fn((p: string) => void opened.push(p)),
  openFileInNewTab: vi.fn((p: string) => void opened.push(p)),
}));

import { ProjectHome } from "@features/agent/web/components/project-home";
import type { ProjectClient, ProjectDetail } from "@features/agent/web/lib/project-client";
import { useAgentStore } from "@features/agent/web/stores/agent-store";
import { AGENT_PANE_DEFAULT_WIDTH, usePaneStore } from "@features/agent/web/stores/pane-store";
import { useWorkspaceStore } from "@/stores/workspace-store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const project: ProjectDetail = {
  path: "Projects/Acme",
  id: "p1",
  name: "Acme",
  description: "Client work",
  createdAt: 1,
  lastUsedAt: 1,
  archivedAt: null,
  inclusions: [{ kind: "folder", path: "Clients/Acme", raw: "Clients/Acme/" }],
  exclusions: [],
  hasAgentsMd: true,
  hasClaudeMd: false,
  unsupported: ["file.pdf"],
  webUrls: [],
  youtubeUrls: [],
  agentMode: null,
  icon: null,
  color: null,
  warnings: [],
};

function client(over: Partial<ProjectClient> = {}): ProjectClient {
  return {
    list: vi.fn(async () => []),
    read: vi.fn(async () => project),
    create: vi.fn(),
    make: vi.fn(async () => project),
    update: vi.fn(async () => project),
    archive: vi.fn(async () => project),
    inspectFolder: vi.fn(),
    manifest: vi.fn(async () => ({
      manifest: {
        entries: [
          {
            kind: "folder",
            label: "Clients/Acme/",
            count: 12,
            countText: "12 files",
            samples: [],
            warning: null,
          },
        ],
        more: 0,
        exclusions: [],
        unsupported: ["file.pdf"],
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
beforeEach(() => {
  opened.length = 0;
  useWorkspaceStore.setState({ root: "/vault" });
  usePaneStore.setState({ open: false, width: AGENT_PANE_DEFAULT_WIDTH });
  useAgentStore.setState({
    chats: {},
    order: [],
    activeChatId: null,
    view: "project",
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const button = (text: string) =>
  [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === text)!;

const menuItem = (label: string) =>
  [...document.querySelectorAll<HTMLButtonElement>("[role=menuitem]")].find(
    (b) => b.textContent === label,
  )!;

describe("ProjectHome", () => {
  it("shows description, resolved sources with warnings, and a recent-chats slot", async () => {
    await act(async () =>
      root.render(
        <ProjectHome
          projectPath="Projects/Acme"
          recentChats={<p>slot content</p>}
          client={client()}
        />,
      ),
    );
    await act(async () => {});
    const text = container.textContent ?? "";
    expect(text).toContain("Acme");
    expect(text).toContain("Client work");
    expect(text).toContain("Clients/Acme/");
    expect(text).toContain("12 files");
    expect(text).toContain("unsupported source");
    expect(text).toContain("slot content");
  });

  it("opens AGENTS.md as a note and starts a chat in the project", async () => {
    await act(async () =>
      root.render(<ProjectHome projectPath="Projects/Acme" client={client()} />),
    );
    await act(async () => {});
    await act(async () => button("Open").click());
    expect(opened).toEqual(["/vault/Projects/Acme/AGENTS.md"]);
    await act(async () => button("New chat in project").click());
    const s = useAgentStore.getState();
    expect(s.chats[s.activeChatId!]!.projectPath).toBe("Projects/Acme");
    expect(s.view).toBe("chat");
  });

  it("offers to create a missing AGENTS.md without overwriting (make is idempotent)", async () => {
    const c = client({ read: vi.fn(async () => ({ ...project, hasAgentsMd: false })) });
    await act(async () => root.render(<ProjectHome projectPath="Projects/Acme" client={c} />));
    await act(async () => {});
    await act(async () => button("Create AGENTS.md").click());
    expect(c.make).toHaveBeenCalledWith({ path: "Projects/Acme", createAgentsMd: true });
  });

  it("has no actions menu and no Archive; the icon opens the icon picker", async () => {
    await act(async () =>
      root.render(<ProjectHome projectPath="Projects/Acme" client={client()} />),
    );
    await act(async () => {});
    expect(container.querySelector("[aria-label='Project actions']")).toBeNull();
    expect(container.textContent).not.toContain("Archive");
    const icon = container.querySelector<HTMLButtonElement>("button[aria-label='Change icon']")!;
    expect(icon.title).toBe("Change icon…");
    await act(async () => icon.click());
    await act(async () => {});
    expect(document.querySelector("input[aria-label='Search icons']")).not.toBeNull();
  });

  it("with no project shows the Projects list with New project", async () => {
    await act(async () => root.render(<ProjectHome projectPath={null} client={client()} />));
    await act(async () => button("New project").click());
    expect(useAgentStore.getState().newProjectDialog.open).toBe(true);
  });
});
