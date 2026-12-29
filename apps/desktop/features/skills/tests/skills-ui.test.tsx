// The page, the form and the agent's card, over a mocked IPC. The rules are Rust's; these tests hold
// what the UI does with the answers: the switches go through the one command, an invalid skill says
// why, the form shows the validator's findings and only Create sends a typed value, the card shows
// every file in full and a secret value goes to the answer command and to nothing else.
// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
const navigateToFile = vi.fn();
vi.mock("@/lib/link-activation", () => ({
  openPath: (p: string, intent: string) => navigateToFile(p, intent),
}));
const confirmAction = vi.fn();
vi.mock("@/lib/tauri", () => ({
  confirmAction: (...a: unknown[]) => confirmAction(...a),
}));

const ipc = vi.hoisted(() => ({
  skillsInventory: vi.fn(),
  skillsCheck: vi.fn(),
  skillsCreate: vi.fn(),
  skillsFormFolders: vi.fn(),
  skillsSetEnabled: vi.fn(),
  skillsDelete: vi.fn(),
  skillsMoveToAgents: vi.fn(),
  skillsRemoveClaudeCopy: vi.fn(),
  skillsReveal: vi.fn(),
  skillsSecretNames: vi.fn(),
  skillsReviewGet: vi.fn(),
  skillsReviewAnswer: vi.fn(),
  skillsOpenSecretEntry: vi.fn(),
  skillsFormSecretEntry: vi.fn(),
  skillsAllowances: vi.fn(),
  skillsAllowanceRevoke: vi.fn(),
  skillsClaudeFolderPlan: vi.fn(),
  skillsClaudeFolderApply: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);
const chat = vi.hoisted(() => ({ ask: vi.fn(), available: true }));
vi.mock("../web/lib/ask-agent", async (orig) => ({
  ...(await orig<typeof import("../web/lib/ask-agent")>()),
  canAskAgent: () => chat.available,
  askAgent: chat.ask,
}));

import { useSettingsStore } from "@/stores/settings-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import type { DiskSkill, SkillRow } from "../web/ipc";
import { NewSkillForm } from "../web/components/new-skill-form";
import { SkillToolCard } from "../web/components/skill-cards";
import { createFeatureHost } from "@/lib/features/registry";
import skillsFeature from "../web/index";
import type { ToolCardProps } from "@/lib/features/agent-tool-cards";
import { ToolRow } from "@features/agent/web/components/tool-row";
import { PinnedStack } from "@features/agent/web/components/pinned-stack";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { useCardAnswers } from "@features/agent/web/stores/card-answers-store";
import type { Chat, ToolBlock } from "@features/agent/web/lib/transcript";

const cardHost = createFeatureHost({ onError: () => {} });

/** The pane around a card: the transcript row and the real pinned stack, over a one-block chat
 *  (the call a shell row carries the result of; the card is found from its marker). */
function PaneCard(
  p: Omit<ToolCardProps, "pinned" | "answer" | "onAnswer" | "chatId"> & { chatId: string },
) {
  // only a review waits for the user and lives in the pane's stack; the other cards are under
  // their row on their own
  if (!p.result?.includes('"status":"review"')) return <SkillToolCard {...p} />;
  const block = {
    kind: "tool",
    id: "t1",
    messageId: "m1",
    tool: "Bash",
    parentToolCallId: null,
    inputText: "",
    input: { command: "writer skill_update" },
    hasInput: true,
    status: "ok",
    output: p.result,
    truncated: false,
    permission: null,
  } as ToolBlock;
  const chat = {
    chatId: p.chatId,
    pendingPermissions: [],
    turns: [{ id: "u1", blocks: [block] }],
  } as unknown as Chat;
  return (
    <ChatIdContext.Provider value={p.chatId}>
      <ToolRow block={block} />
      <PinnedStack chat={chat} queued={undefined} />
    </ChatIdContext.Provider>
  );
}
import { SkillsSection } from "../web/components/skills-section";
import linkedFixture from "./fixtures/linked-row.json";
import type { FolderRow } from "@/lib/secret-copy";

/** One folder of a run as the app sends it. */
const folderRow = (
  folder: string,
  mode: FolderRow["mode"] = "read",
  extra: Partial<FolderRow> = {},
): FolderRow => ({
  folder,
  declared: null,
  mode,
  writePending: false,
  hasSocket: false,
  sockets: false,
  hidden: [],
  loginTokens: [],
  ...extra,
});

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const LIMITS = { name: 64, description: 1024 };
let container: HTMLElement;
let root: Root;

const skill = (over: Partial<DiskSkill>): DiskSkill => ({
  name: "a",
  description: "does a thing",
  scope: "vault",
  path: ".agents/skills/a/SKILL.md",
  invoke: "a",
  shadows: [],
  dir: ".agents/skills/a",
  project: null,
  native: false,
  enabled: true,
  findings: [],
  heldBack: null,
  secrets: [],
  folders: [],
  hasScripts: true,
  agentMade: false,
  alsoInClaude: null,
  writable:
    !over.native &&
    (over.scope ?? "vault") !== "global" &&
    (over.scope ?? "vault") !== "writer" &&
    !over.linked,
  linked: null,
  realDir: null,
  ...over,
});
const row = (over: Partial<DiskSkill>, owner: string | null = null): SkillRow => ({
  skill: skill(over),
  owner,
  trust: null,
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))));
async function mount(node: React.ReactNode) {
  await act(async () => root.render(node));
  await flush();
}
// a fresh page: the same element type would keep the first one's state
async function remount(node: React.ReactNode) {
  await act(async () => root.render(null));
  await mount(node);
}
const type = async (el: HTMLInputElement | HTMLTextAreaElement, value: string) => {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement;
  await act(async () => {
    Object.getOwnPropertyDescriptor(proto.prototype, "value")!.set!.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

beforeEach(() => {
  useCardAnswers.setState({ answers: {} });
  cardHost.register(skillsFeature);
  vi.clearAllMocks();
  navigateToFile.mockResolvedValue(undefined);
  chat.ask.mockResolvedValue(undefined);
  ipc.skillsReveal.mockResolvedValue(undefined);
  useWorkspaceStore.setState({ root: "/vault" });
  chat.available = true;
  useSettingsStore.setState({ settings: {} });
  ipc.skillsCheck.mockResolvedValue({ findings: [], limits: LIMITS });
  ipc.skillsFormFolders.mockResolvedValue([]);
  ipc.skillsSecretNames.mockResolvedValue(["JIRA_SITE"]);
  ipc.skillsSetEnabled.mockResolvedValue(undefined);
  ipc.skillsAllowances.mockResolvedValue([]);
  ipc.skillsClaudeFolderPlan.mockResolvedValue({ replace: [], refused: [], skipped: 0 });
  ipc.skillsClaudeFolderApply.mockResolvedValue({ replace: [], refused: [], skipped: 0 });
  ipc.skillsAllowanceRevoke.mockResolvedValue(undefined);
  ipc.skillsMoveToAgents.mockResolvedValue(".agents/skills/b");
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  for (const id of cardHost.list()) await cardHost.unregister(id);
  await act(async () => root.unmount());
  container.remove();
});

describe("Settings > Agent > Skills", () => {
  const inventory = {
    projects: ["Projects/Sprints"],
    rows: [
      row({
        name: "jira-sprint",
        scope: "project",
        project: "Projects/Sprints",
        dir: "Projects/Sprints/.agents/skills/jira-sprint",
        secrets: ["JIRA_TOKEN"],
      }),
      row({
        name: "standup",
        hasScripts: false,
        findings: [
          {
            severity: "hint",
            code: "no-script",
            field: null,
            message: "Instructions only: a script would make it repeatable",
          },
        ],
      }),
      row({
        name: "Release_Notes",
        findings: [
          {
            severity: "error",
            code: "name-chars",
            field: "name",
            message: "the name uses lowercase letters",
          },
        ],
      }),
      row({
        name: "book-notes",
        native: true,
        dir: ".claude/skills/book-notes",
        path: ".claude/skills/book-notes/SKILL.md",
      }),
      row(
        { name: "writer-python", scope: "writer", native: true, dir: "/d/writer-python" },
        "Python sandbox",
      ),
    ],
  };

  it("groups by place, shows the switches, the pills and each problem in its tone", async () => {
    ipc.skillsInventory.mockResolvedValue(inventory);
    await mount(<SkillsSection />);
    const groups = [...container.querySelectorAll("[data-skills-group]")].map((g) =>
      g.getAttribute("data-skills-group"),
    );
    expect(groups).toEqual(["project:Projects/Sprints", "vault", "writer"]);
    const jira = container.querySelector('[data-skill="jira-sprint"]')!;
    expect(jira.textContent).toContain("scripts");
    expect(jira.textContent).toContain("JIRA_TOKEN");
    expect(
      container.querySelector('[data-skill="standup"] [data-skill-issue="hint"]')!.textContent,
    ).toContain("script would make it repeatable");
    expect(
      container.querySelector('[data-skill="Release_Notes"] [data-skill-issue="error"]')!
        .textContent,
    ).toContain("Not loaded");
    const bad = container.querySelector(
      '[data-skill="Release_Notes"] [role="switch"]',
    ) as HTMLButtonElement;
    expect(bad.disabled).toBe(true);
    const native = container.querySelector('[data-skill="book-notes"]')!;
    expect((native.querySelector('[role="switch"]') as HTMLButtonElement).disabled).toBe(false);
    expect(native.textContent).toContain(".claude");
    // Writer's own: read-only, no switch
    const writer = container.querySelector('[data-skill="writer-python"]')!;
    expect(writer.querySelector('[role="switch"]')).toBeNull();
    expect(writer.textContent).toContain("Follows its feature");
  });

  it("a switch goes through the one command with the skill's scope, folder and name", async () => {
    ipc.skillsInventory.mockResolvedValue(inventory);
    await mount(<SkillsSection />);
    const sw = container.querySelector(
      '[data-skill="jira-sprint"] [role="switch"]',
    ) as HTMLButtonElement;
    await act(async () => sw.click());
    expect(ipc.skillsSetEnabled).toHaveBeenCalledWith(
      "project",
      "Projects/Sprints/.agents/skills/jira-sprint",
      "jira-sprint",
      false,
    );
    expect(ipc.skillsInventory).toHaveBeenCalledTimes(2);
  });

  it("the menu of a .claude skill keeps Move to .agents", async () => {
    ipc.skillsInventory.mockResolvedValue(inventory);
    await mount(<SkillsSection />);
    await act(async () =>
      (container.querySelector('[aria-label="More for book-notes"]') as HTMLButtonElement).click(),
    );
    const item = [...document.querySelectorAll('[role="menuitem"]')].find((b) =>
      b.textContent?.includes("Move to .agents"),
    ) as HTMLElement;
    await act(async () => item.click());
    expect(ipc.skillsMoveToAgents).toHaveBeenCalledWith(".claude/skills/book-notes");
  });

  describe("a row's Open SKILL.md and Reveal", () => {
    const pick = async (name: string, label: string) => {
      await act(async () =>
        (container.querySelector(`[aria-label="More for ${name}"]`) as HTMLButtonElement).click(),
      );
      const item = [...document.querySelectorAll('[role="menuitem"]')].find(
        (b) => b.textContent === label,
      ) as HTMLElement;
      await act(async () => item.click());
      await flush();
    };
    const mountOne = async (over: Partial<DiskSkill> = {}) => {
      ipc.skillsInventory.mockResolvedValue({
        projects: [],
        rows: [
          row({ name: "x", path: ".agents/skills/x/SKILL.md", dir: ".agents/skills/x", ...over }),
        ],
      });
      await remount(<SkillsSection />);
    };

    it("Open uses the absolute path, beside Settings; Reveal asks Rust for the listed row", async () => {
      await mountOne();
      await pick("x", "Open SKILL.md");
      expect(navigateToFile).toHaveBeenCalledWith(
        "/vault/.agents/skills/x/SKILL.md",
        "new-tab-active",
      );
      await pick("x", "Reveal");
      expect(ipc.skillsReveal).toHaveBeenCalledWith("vault", ".agents/skills/x", false);
    });

    it("a linked row opens its real file (the path Rust sends)", async () => {
      ipc.skillsInventory.mockResolvedValue({
        projects: [],
        rows: [row({ ...(linkedFixture.skill as Partial<DiskSkill>) })],
      });
      await remount(<SkillsSection />);
      await pick("viaclaude", "Open SKILL.md");
      expect(navigateToFile).toHaveBeenCalledWith(
        "/vault/Store/skills/viaclaude/SKILL.md",
        "new-tab-active",
      );
    });

    it("a global skill is shown in the file manager through Rust, with no path from the page", async () => {
      await mountOne({
        scope: "global",
        path: "/Users/a/.agents/skills/x/SKILL.md",
        dir: "/Users/a/.agents/skills/x",
      });
      await pick("x", "Reveal");
      expect(ipc.skillsReveal).toHaveBeenCalledWith("global", "/Users/a/.agents/skills/x", false);
      await pick("x", "Open SKILL.md");
      expect(ipc.skillsReveal).toHaveBeenCalledWith("global", "/Users/a/.agents/skills/x", true);
      expect(navigateToFile).not.toHaveBeenCalled();
    });

    it("show a rejection on the page, and no vault is said, not skipped", async () => {
      await mountOne();
      navigateToFile.mockRejectedValue(new Error("it is gone"));
      await pick("x", "Open SKILL.md");
      expect(container.querySelector('[role="alert"]')!.textContent).toContain("it is gone");
      ipc.skillsReveal.mockRejectedValue(new Error("not found"));
      await pick("x", "Reveal");
      expect(container.querySelector('[role="alert"]')!.textContent).toContain("not found");
      useWorkspaceStore.setState({ root: null });
      await pick("x", "Open SKILL.md");
      expect(container.querySelector('[role="alert"]')!.textContent).toContain("No vault is open");
    });
  });

  it("the scope tabs and the search narrow the list", async () => {
    ipc.skillsInventory.mockResolvedValue(inventory);
    await mount(<SkillsSection />);
    const tab = (label: string) =>
      [...container.querySelectorAll('[aria-label="Scope"] button')].find(
        (b) => b.textContent === label,
      ) as HTMLButtonElement;
    await act(async () => tab("Vault").click());
    expect(container.querySelector('[data-skill="jira-sprint"]')).toBeNull();
    expect(container.querySelector('[data-skill="standup"]')).not.toBeNull();
    await act(async () => tab("All").click());
    await type(container.querySelector('[aria-label="Search skills"]') as HTMLInputElement, "jira");
    expect(container.querySelectorAll("[data-skill]")).toHaveLength(1);
  });

  it("says so when the list cannot be read", async () => {
    ipc.skillsInventory.mockRejectedValue("No workspace");
    await mount(<SkillsSection />);
    expect(container.querySelector('[role="alert"]')!.textContent).toContain("No workspace");
  });
});

const finding = (severity: "error" | "hint", code: string, message: string) => ({
  severity,
  code,
  field: null,
  message,
});
const NO_SCRIPT = finding(
  "hint",
  "no-script",
  "Instructions only: a script would make it repeatable",
);

describe("Fix skills", () => {
  const rows = () => [
    row({ name: "ok" }),
    row({
      name: "standup",
      hasScripts: false,
      findings: [NO_SCRIPT],
    }),
    row({
      name: "Release_Notes",
      dir: ".agents/skills/Release_Notes",
      findings: [finding("error", "name-chars", "the name uses lowercase letters")],
    }),
    // not writable: never counted, listed for the user in the message
    row({
      name: "aws-cost",
      native: true,
      dir: ".claude/skills/aws-cost",
      findings: [finding("error", "yaml", "The front matter is not valid YAML.")],
    }),
  ];
  const fix = () => container.querySelector("[data-fix-skills]") as HTMLButtonElement | null;
  const yamlError = finding("error", "yaml", "The front matter is not valid YAML.");
  // reached through a link, shaped as Rust sends it (`tests/fixtures/linked-row.json`)
  const linked = row({ ...(linkedFixture.skill as Partial<DiskSkill>), findings: [yamlError] });
  const global = row({
    name: "g",
    scope: "global",
    dir: "/Users/someone/.agents/skills/g",
    findings: [NO_SCRIPT],
  });
  const byHandLine = () => container.querySelector("[data-skills-by-hand]")?.textContent;

  it("counts only what skill_update can write, beside New skill", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: rows() });
    await remount(<SkillsSection />);
    expect(fix()!.textContent).toBe("Fix 2 skills");
    expect(fix()!.nextElementSibling?.textContent).toBe("New skill");
    // one skill: singular
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [rows()[1]!] });
    await remount(<SkillsSection />);
    expect(fix()!.textContent).toBe("Fix 1 skill");
    // a clean list, only a global skill, a link or a .claude one: no button
    for (const only of [[rows()[0]!, global], [linked], [rows()[3]!]]) {
      ipc.skillsInventory.mockResolvedValue({ projects: [], rows: only });
      await remount(<SkillsSection />);
      expect(fix()).toBeNull();
    }
    // and none while the agent is off, since there is nobody to ask
    chat.available = false;
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: rows() });
    await remount(<SkillsSection />);
    expect(fix()).toBeNull();
  });

  it("a vault whose skills are all behind a link or in .claude says so in one line, no button", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [linked, rows()[3]!] });
    await remount(<SkillsSection />);
    expect(fix()).toBeNull();
    expect(byHandLine()).toBe(
      "2 skills can't be fixed by the agent: reached through a link or in .claude.",
    );
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [linked] });
    await remount(<SkillsSection />);
    expect(byHandLine()).toContain("1 skill can't be fixed");
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [rows()[1]!] });
    await remount(<SkillsSection />);
    expect(byHandLine()).toBeUndefined();
  });

  it("opens a chat at the vault root whose first message lists the writable skills and their findings", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: rows() });
    await remount(<SkillsSection />);
    await act(async () => fix()!.click());
    expect(chat.ask).toHaveBeenCalledTimes(1);
    const [message, project] = chat.ask.mock.calls[0]!;
    expect(project).toBeNull();
    expect(message).toContain("skill_update");
    expect(message).toContain("writer-skills");
    const writable = message.split("\n\n")[2]!;
    expect(writable).toContain("standup");
    expect(writable).toContain("Release_Notes");
    expect(writable).not.toContain("aws-cost");
    expect(writable).not.toContain("- ok");
    // the .claude skill is for the user: named after a heading that says not to edit it
    const rest = message.split("\n\n").slice(3).join("\n\n");
    expect(rest).toContain("do not edit them");
    expect(rest).toContain("aws-cost");
  });

  it("a row's Ask the agent to add one starts the same flow for that skill alone", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: rows() });
    await remount(<SkillsSection />);
    const link = [...container.querySelectorAll('[data-skill="standup"] button')].find(
      (b) => b.textContent === "Ask the agent to add one",
    ) as HTMLButtonElement;
    await act(async () => link.click());
    const [message, project] = chat.ask.mock.calls[0]!;
    expect(project).toBeNull();
    expect(message).toContain("standup");
    expect(message).toContain(NO_SCRIPT.message);
    expect(message).not.toContain("Release_Notes");
    // a .claude skill has the hint without the link: it moves first
    const native = row({ native: true, dir: ".claude/skills/n", findings: [NO_SCRIPT] });
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [native] });
    await remount(<SkillsSection />);
    expect(container.querySelector("[data-skill] button[class*='underline']")).toBeNull();
  });
});

describe("One row per skill", () => {
  const twin = (relation: "linked" | "same" | "differs", over: Partial<DiskSkill> = {}) =>
    row({
      name: "pair",
      dir: ".agents/skills/pair",
      alsoInClaude: { dir: ".claude/skills/pair", relation, linked: null, findings: [] },
      ...over,
    });
  const link = (text: string) =>
    [...container.querySelectorAll('[data-skill="pair"] button')].find(
      (b) => b.textContent === text,
    ) as HTMLButtonElement | undefined;
  const menu = async () => {
    await act(async () =>
      (container.querySelector('[aria-label="More for pair"]') as HTMLButtonElement).click(),
    );
    return [...document.querySelectorAll('[role="menuitem"]')].map((i) => i.textContent);
  };

  it("a linked pair says so, with no move and no remove", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [twin("linked")] });
    await remount(<SkillsSection />);
    const card = container.querySelector('[data-skill="pair"]')!;
    expect(container.querySelectorAll("[data-skill]")).toHaveLength(1);
    expect(card.textContent).toContain("linked in .claude");
    expect(link("Remove the .claude copy")).toBeUndefined();
    expect((await menu()).join()).not.toContain("Move to .agents");
    // its own switch stays, on the .agents folder
    await act(async () => (card.querySelector('[role="switch"]') as HTMLButtonElement).click());
    expect(ipc.skillsSetEnabled).toHaveBeenCalledWith(
      "vault",
      ".agents/skills/pair",
      "pair",
      false,
    );
  });

  it("two copies say same or differs; removing asks first and says when they differ", async () => {
    for (const [relation, words] of [
      ["same", "the same files"],
      ["differs", "its changes are lost"],
    ] as const) {
      ipc.skillsRemoveClaudeCopy.mockResolvedValue(relation);
      ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [twin(relation)] });
      await remount(<SkillsSection />);
      expect(container.querySelector('[data-skill="pair"]')!.textContent).toContain(
        `also in .claude: ${relation}`,
      );
      await act(async () => link("Remove the .claude copy")!.click());
      const dialog = document.querySelector('[role="alertdialog"]')!;
      expect(dialog.textContent).toContain(words);
      // nothing is trashed until the dialog is confirmed
      expect(ipc.skillsRemoveClaudeCopy).not.toHaveBeenCalled();
      const confirm = [...dialog.querySelectorAll("button")].find(
        (b) => b.textContent === "Move to trash",
      )!;
      await act(async () => confirm.click());
      await flush();
      expect(ipc.skillsRemoveClaudeCopy).toHaveBeenCalledWith(".agents/skills/pair");
      ipc.skillsRemoveClaudeCopy.mockClear();
    }
  });

  const deleteItem = () =>
    [...document.querySelectorAll('[role="menuitem"]')].find((i) =>
      i.textContent?.includes("Delete to trash"),
    ) as HTMLElement;
  const confirmDelete = async () => {
    const dialog = document.querySelector('[role="alertdialog"]')!;
    const ok = [...dialog.querySelectorAll("button")].find(
      (b) => b.textContent === "Move to trash",
    )!;
    await act(async () => ok.click());
    await flush();
  };

  it("Delete of a paired row asks first, names the paths, and acts on the .agents entry", async () => {
    ipc.skillsDelete.mockResolvedValue(undefined);
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [twin("same")] });
    await remount(<SkillsSection />);
    await menu();
    await act(async () => deleteItem().click());
    const text = document.querySelector('[role="alertdialog"]')!.textContent!;
    expect(text).toContain(".agents/skills/pair");
    expect(text).toContain(".claude/skills/pair");
    expect(ipc.skillsDelete).not.toHaveBeenCalled();
    await confirmDelete();
    expect(ipc.skillsDelete).toHaveBeenCalledWith(".agents/skills/pair");
  });

  it("Delete of a linked row names both the listed folder and the one that goes to the trash", async () => {
    ipc.skillsDelete.mockResolvedValue(undefined);
    ipc.skillsInventory.mockResolvedValue({
      projects: [],
      rows: [twin("linked", { linked: "folder", realDir: ".claude/skills/pair", writable: false })],
    });
    await remount(<SkillsSection />);
    await menu();
    await act(async () => deleteItem().click());
    const text = document.querySelector('[role="alertdialog"]')!.textContent!;
    expect(text).toContain("`.agents/skills/pair`".replace(/`/g, ""));
    expect(text).toContain("moves .claude/skills/pair to the trash");
    await confirmDelete();
    expect(ipc.skillsDelete).toHaveBeenCalledWith(".agents/skills/pair");
    // an own-entry link says the target stays
    ipc.skillsInventory.mockResolvedValue({
      projects: [],
      rows: [
        row({
          name: "pair",
          dir: ".agents/skills/pair",
          linked: "entry",
          realDir: ".claude/skills/pair",
          writable: false,
        }),
      ],
    });
    await remount(<SkillsSection />);
    await menu();
    await act(async () => deleteItem().click());
    expect(document.querySelector('[role="alertdialog"]')!.textContent).toContain(
      ".claude/skills/pair stays",
    );
  });

  it("Delete of a plain row asks nothing", async () => {
    ipc.skillsDelete.mockResolvedValue(undefined);
    ipc.skillsInventory.mockResolvedValue({
      projects: [],
      rows: [row({ name: "pair", dir: ".agents/skills/pair" })],
    });
    await remount(<SkillsSection />);
    await menu();
    await act(async () => deleteItem().click());
    expect(document.querySelector('[role="alertdialog"]')).toBeNull();
    expect(ipc.skillsDelete).toHaveBeenCalledWith(".agents/skills/pair");
  });
});

describe("Settings > Agent > Skills, switches and Claude Code outside Writer", () => {
  const FOLDER = "workspace.claude-skills-folder";
  const setSetting = vi.fn(async () => {});
  const none = { replace: [], refused: [], skipped: 0 };
  const toggle = () =>
    container.querySelector("[data-skills-claude-folder] [role='switch']") as HTMLButtonElement;
  const status = () => container.querySelector("[data-skills-claude-folder-status]");

  beforeEach(() => {
    setSetting.mockClear();
    useSettingsStore.setState({ settings: { [FOLDER]: false }, setSetting });
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    ipc.skillsClaudeFolderPlan.mockResolvedValue(none);
    ipc.skillsClaudeFolderApply.mockResolvedValue(none);
    confirmAction.mockResolvedValue(true);
  });

  it("says in one line where the switches apply", async () => {
    await mount(<SkillsSection />);
    const line = container.querySelector("[data-skills-scope-line]")!;
    expect(line.textContent).toBe(
      "Switches apply to agents Writer starts; with Claude Code outside Writer on, also to Claude Code in a terminal.",
    );
  });

  it("a .claude skill has an ordinary switch and no line that says it cannot be stopped", async () => {
    ipc.skillsInventory.mockResolvedValue({
      projects: [],
      rows: [
        row({
          name: "book-notes",
          native: true,
          dir: ".claude/skills/book-notes",
          path: ".claude/skills/book-notes/SKILL.md",
        }),
      ],
    });
    await mount(<SkillsSection />);
    const native = container.querySelector('[data-skill="book-notes"]')!;
    expect((native.querySelector('[role="switch"]') as HTMLButtonElement).disabled).toBe(false);
    expect(native.textContent).not.toContain("cannot stop");
    await act(async () => (native.querySelector('[role="switch"]') as HTMLButtonElement).click());
    expect(ipc.skillsSetEnabled).toHaveBeenCalledWith(
      "vault",
      ".claude/skills/book-notes",
      "book-notes",
      false,
    );
  });

  it("turning it on writes the setting, then brings the folders to it, with no question when nothing is in the way", async () => {
    await mount(<SkillsSection />);
    await act(async () => toggle().click());
    await flush();
    expect(confirmAction).not.toHaveBeenCalled();
    expect(setSetting).toHaveBeenCalledWith(FOLDER, true);
    expect(ipc.skillsClaudeFolderApply).toHaveBeenCalledWith([]);
  });

  it("an existing link to .agents/skills is replaced only after the user confirms it, folder by folder", async () => {
    ipc.skillsClaudeFolderPlan.mockResolvedValue({ ...none, replace: [".claude/skills"] });
    confirmAction.mockResolvedValue(false);
    await mount(<SkillsSection />);
    await act(async () => toggle().click());
    await flush();
    expect(confirmAction).toHaveBeenCalledTimes(1);
    expect(confirmAction.mock.calls[0]![0]).toContain(".claude/skills links to .agents/skills.");
    expect(setSetting).not.toHaveBeenCalled();
    expect(ipc.skillsClaudeFolderApply).not.toHaveBeenCalled();
    confirmAction.mockResolvedValue(true);
    await act(async () => toggle().click());
    await flush();
    expect(setSetting).toHaveBeenCalledWith(FOLDER, true);
    expect(ipc.skillsClaudeFolderApply).toHaveBeenCalledWith([".claude/skills"]);
  });

  it("several links read in the plural", async () => {
    ipc.skillsClaudeFolderPlan.mockResolvedValue({
      ...none,
      replace: [".claude/skills", "P/.claude/skills"],
    });
    await mount(<SkillsSection />);
    await act(async () => toggle().click());
    await flush();
    expect(confirmAction.mock.calls[0]![0]).toContain(
      ".claude/skills, P/.claude/skills link to .agents/skills.",
    );
  });

  it("turning it off writes the setting and removes what Writer made, asking nothing", async () => {
    useSettingsStore.setState({ settings: { [FOLDER]: true }, setSetting });
    await mount(<SkillsSection />);
    ipc.skillsClaudeFolderPlan.mockClear();
    await act(async () => toggle().click());
    await flush();
    expect(ipc.skillsClaudeFolderPlan).not.toHaveBeenCalled();
    expect(setSetting).toHaveBeenCalledWith(FOLDER, false);
    expect(ipc.skillsClaudeFolderApply).toHaveBeenCalledWith([]);
  });

  it("one line says what was left, what was not linked and what waits, and Replace asks then applies", async () => {
    useSettingsStore.setState({ settings: { [FOLDER]: true }, setSetting });
    ipc.skillsClaudeFolderPlan.mockResolvedValue({
      replace: ["P/.claude/skills"],
      refused: [".claude/skills"],
      skipped: 2,
    });
    await mount(<SkillsSection />);
    const line = status()!;
    expect(line.textContent).toContain("Left as it is: .claude/skills.");
    expect(line.textContent).toContain("2 skills not linked: something else is there.");
    expect(line.textContent).toContain("P/.claude/skills links to .agents/skills.");
    const replace = [...line.querySelectorAll("button")].find((b) => b.textContent === "Replace")!;
    await act(async () => (replace as HTMLButtonElement).click());
    await flush();
    expect(ipc.skillsClaudeFolderApply).toHaveBeenCalledWith(["P/.claude/skills"]);
  });

  it("shows no line when everything is as asked, or the setting is off", async () => {
    await mount(<SkillsSection />);
    expect(status()).toBeNull();
    useSettingsStore.setState({ settings: { [FOLDER]: false }, setSetting });
    ipc.skillsClaudeFolderPlan.mockResolvedValue({ ...none, refused: ["x"] });
    await mount(<SkillsSection />);
    expect(status()).toBeNull();
  });
});

describe("Settings > Agent > Skills, allowed to run", () => {
  const allowed = [
    {
      key: "k1",
      skill: "jira-sprint",
      project: "Projects/Sprints",
      folder: "x",
      secrets: [],
      folders: [],
      missing: false,
    },
    {
      key: "k2",
      skill: "tidy",
      project: "",
      folder: "y",
      secrets: [],
      folders: [],
      missing: false,
    },
  ];

  it("lists each skill with its project and revokes one", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    ipc.skillsAllowances.mockResolvedValueOnce(allowed).mockResolvedValueOnce([allowed[1]!]);
    await remount(<SkillsSection />);
    const rows = [...container.querySelectorAll("[data-skill-allowance]")];
    expect(rows.map((r) => r.textContent)).toEqual([
      expect.stringContaining("jira-sprint in Projects/Sprints"),
      expect.stringContaining("tidy in the vault"),
    ]);
    const revoke = rows[0]!.querySelector("button") as HTMLButtonElement;
    await act(async () => revoke.click());
    await flush();
    expect(ipc.skillsAllowanceRevoke).toHaveBeenCalledWith("k1");
    expect(container.querySelectorAll("[data-skill-allowance]")).toHaveLength(1);
  });

  it("an allowance shows its secrets and folders as pills, the mode of a written one said", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    ipc.skillsAllowances.mockResolvedValue([
      {
        ...allowed[0]!,
        secrets: ["JIRA_TOKEN"],
        folders: [folderRow("~/.aws"), folderRow("~/.aws/sso/cache", "readWrite")],
      },
    ]);
    await remount(<SkillsSection />);
    const row = container.querySelector("[data-skill-allowance]")!;
    expect(
      [...row.querySelectorAll("[data-skill-allowance-secret]")].map((e) => e.textContent),
    ).toEqual(["JIRA_TOKEN"]);
    expect(
      [...row.querySelectorAll("[data-skill-allowance-folder]")].map((e) => e.textContent),
    ).toEqual(["~/.aws", "~/.aws/sso/cache (read and write)"]);
  });

  it("marks an allowance whose skill folder is gone as Missing, with Revoke", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    ipc.skillsAllowances.mockResolvedValue([{ ...allowed[1]!, missing: true }, allowed[0]!]);
    await remount(<SkillsSection />);
    const rows = [...container.querySelectorAll("[data-skill-allowance]")];
    expect(rows[0]!.textContent).toContain("Missing");
    expect(rows[0]!.querySelector("button")?.textContent).toBe("Revoke");
    expect(rows[1]!.textContent).not.toContain("Missing");
  });

  it("shows nothing while no skill is allowed", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    await remount(<SkillsSection />);
    expect(container.querySelector("[data-skills-allowances]")).toBeNull();
  });
});

describe("the New skill form", () => {
  const fill = async () => {
    await type(container.querySelector("#sk-name") as HTMLInputElement, "jira-sprint");
    await type(
      container.querySelector("#sk-desc") as HTMLInputElement,
      "Moves tickets. Use when asked.",
    );
    await act(async () => void (await new Promise((r) => setTimeout(r, 260))));
  };

  it("shows what the validator answers and holds Create while it finds an error", async () => {
    ipc.skillsCheck.mockResolvedValue({
      findings: [
        {
          severity: "error",
          code: "name-chars",
          field: "name",
          message: "The name uses lowercase letters, digits and hyphens only.",
        },
      ],
      limits: LIMITS,
    });
    await mount(<NewSkillForm projects={["Projects/Sprints"]} onDone={() => {}} />);
    await fill();
    expect(container.querySelector("[data-skill-name-msg]")!.textContent).toContain(
      "lowercase letters",
    );
    expect((container.querySelector('button[type="submit"]') as HTMLButtonElement).disabled).toBe(
      true,
    );
    // the form asked the one validator, with what it holds
    expect(ipc.skillsCheck).toHaveBeenLastCalledWith(
      expect.objectContaining({ name: "jira-sprint", scripts: true, place: "vault" }),
    );
    // the counters read the limits the validator answered, in characters
    expect(container.querySelector("[data-skill-name-msg]")!.textContent).toContain("11/64");
  });

  it("counts characters and not UTF-16 units against the validator's limits", async () => {
    await mount(<NewSkillForm projects={[]} onDone={() => {}} />);
    await type(container.querySelector("#sk-desc") as HTMLInputElement, "ab\u{1F600}");
    await act(async () => void (await new Promise((r) => setTimeout(r, 260))));
    // three characters, though the emoji is two UTF-16 units
    expect(container.textContent).toContain("3/1024");
  });

  it("the form's home folders show the picker, Read-only by default, and Create sends what the user left", async () => {
    ipc.skillsCreate.mockResolvedValue({
      path: ".agents/skills/jira-sprint/SKILL.md",
      dir: ".agents/skills/jira-sprint",
    });
    ipc.skillsFormFolders.mockResolvedValue([
      folderRow("~/.aws/sso/cache", "readWrite"),
      folderRow("~/plain", "readWrite", { writePending: true }),
    ]);
    await mount(<NewSkillForm projects={[]} onDone={vi.fn()} />);
    await fill();
    const area = container.querySelector("#sk-home") as HTMLTextAreaElement;
    expect(container.querySelector("[data-skill-home-folders-msg]")!.textContent).toBe(
      "One path per line. Read-only is usually enough.",
    );
    await type(area, "~/.aws/sso/cache rw\n~/plain rw");
    await act(async () => void (await new Promise((r) => setTimeout(r, 260))));
    expect(ipc.skillsFormFolders).toHaveBeenLastCalledWith(["~/.aws/sso/cache rw", "~/plain rw"]);
    // a row that asked to write and is not allowed starts Read-only and says so
    expect(container.querySelectorAll("[data-folder-grant]")).toHaveLength(2);
    expect(container.querySelector("[data-folder-asked-to-write]")).not.toBeNull();
    // the cache may write: the user makes it Read-only too
    await act(async () =>
      container
        .querySelector<HTMLButtonElement>('[role="radiogroup"] [data-folder-mode-option="read"]')!
        .click(),
    );
    await act(async () =>
      container
        .querySelector("form")!
        .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
    );
    await flush();
    const sent = ipc.skillsCreate.mock.calls.at(-1)![0];
    expect(sent.folders).toEqual(["~/.aws/sso/cache rw", "~/plain rw"]);
    expect([...sent.readOnly].sort()).toEqual(["~/.aws/sso/cache", "~/plain"]);
  });

  it("a folder line the rules refuse is shown and blocks Create", async () => {
    ipc.skillsFormFolders.mockRejectedValue("EINVAL: ~/.ssh: it holds keys or settings");
    await mount(<NewSkillForm projects={[]} onDone={vi.fn()} />);
    await fill();
    await type(container.querySelector("#sk-home") as HTMLTextAreaElement, "~/.ssh");
    await act(async () => void (await new Promise((r) => setTimeout(r, 260))));
    const said = container.querySelector("[data-skill-home-folders-msg]")!.textContent;
    expect(said).toContain("~/.ssh");
    expect(said).not.toContain("EINVAL");
    const create = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Create",
    )!;
    expect((create as HTMLButtonElement).disabled).toBe(true);
  });

  it("Create sends the names of the secrets, never a value, and the row's Save… opens the entry window", async () => {
    ipc.skillsCreate.mockResolvedValue({
      path: ".agents/skills/jira-sprint/SKILL.md",
      dir: ".agents/skills/jira-sprint",
    });
    ipc.skillsFormSecretEntry.mockResolvedValue(undefined);
    const done = vi.fn();
    await mount(<NewSkillForm projects={[]} onDone={done} />);
    await fill();
    const add = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "+ Add secret",
    )!;
    await act(async () => (add as HTMLButtonElement).click());
    await type(
      container.querySelector('[aria-label="Secret name"]') as HTMLInputElement,
      "jira_token",
    );
    // no field for a value anywhere in the form: a button opens the window for the name
    expect(container.querySelector('input[type="password"]')).toBeNull();
    await act(async () =>
      (container.querySelector('[aria-label="Save JIRA_TOKEN"]') as HTMLButtonElement).click(),
    );
    expect(ipc.skillsFormSecretEntry).toHaveBeenCalledWith("JIRA_TOKEN");
    ipc.skillsFormSecretEntry.mockRejectedValueOnce("EIO: the keychain is locked");
    await act(async () =>
      (container.querySelector('[aria-label="Save JIRA_TOKEN"]') as HTMLButtonElement).click(),
    );
    expect(container.textContent).toContain("the keychain is locked");
    expect(container.textContent).not.toContain("EIO");
    await act(async () => (add as HTMLButtonElement).click());
    await type(
      container.querySelectorAll('[aria-label="Secret name"]')[1] as HTMLInputElement,
      "jira_site",
    );
    // JIRA_SITE is already stored: its row says so and has no button
    expect(container.textContent).toContain("Already stored · granted to Agent");
    expect(container.querySelector('[aria-label="Save JIRA_SITE"]')).toBeNull();
    await act(async () =>
      container
        .querySelector("form")!
        .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
    );
    await flush();
    expect(ipc.skillsCreate).toHaveBeenCalledTimes(1);
    const form = ipc.skillsCreate.mock.calls[0]![0];
    expect(form.secrets).toEqual(["JIRA_TOKEN", "JIRA_SITE"]);
    await act(async () => void (await new Promise((r) => setTimeout(r, 260))));
    expect(ipc.skillsCheck.mock.calls.at(-1)![0].secrets).toEqual(["JIRA_TOKEN", "JIRA_SITE"]);
    expect(navigateToFile).toHaveBeenCalledWith(
      "/vault/.agents/skills/jira-sprint/SKILL.md",
      "new-tab-active",
    );
    expect(done).toHaveBeenCalled();
  });

  it("a failed Create stays on the form and says why, without the value", async () => {
    ipc.skillsCreate.mockRejectedValue("JIRA_TOKEN was not stored");
    const done = vi.fn();
    await mount(<NewSkillForm projects={[]} onDone={done} />);
    await fill();
    await act(async () =>
      container
        .querySelector("form")!
        .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
    );
    await flush();
    expect(done).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')!.textContent).toContain("was not stored");
  });

  it("a created skill that cannot be opened keeps the form and says so", async () => {
    ipc.skillsCreate.mockResolvedValue({ path: ".agents/skills/jira-sprint/SKILL.md" });
    navigateToFile.mockRejectedValue(new Error("it is gone"));
    const done = vi.fn();
    await mount(<NewSkillForm projects={[]} onDone={done} />);
    await fill();
    const submit = () =>
      act(async () =>
        container
          .querySelector("form")!
          .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
      );
    await submit();
    await flush();
    expect(done).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')!.textContent).toContain(
      "created, but it could not be opened: Error: it is gone",
    );
    // a missing vault is the same refusal, not a silent skip
    await act(async () => root.render(null));
    useWorkspaceStore.setState({ root: null });
    await mount(<NewSkillForm projects={[]} onDone={done} />);
    await fill();
    await submit();
    await flush();
    expect(done).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')!.textContent).toContain("No vault is open");
  });
});

describe("the agent's cards", () => {
  const RESULT = (outcome: object, prose = "text") =>
    `${prose}\nwriter-skill ${JSON.stringify(outcome)}`;
  const review = (over: object = {}) =>
    RESULT({
      status: "review",
      tool: "skill_create",
      name: "jira-sprint",
      place: "vault",
      folder: ".agents/skills/jira-sprint",
      reviewId: "review-1",
      ...over,
    });
  const preview = {
    kind: "create",
    name: "jira-sprint",
    place: "Projects/Sprints",
    folder: "Projects/Sprints/.agents/skills/jira-sprint",
    files: [
      { path: "SKILL.md", text: "---\nname: jira-sprint\n---\n\n## Steps\nRun it." },
      { path: "scripts/run.py", text: "print('hello')" },
    ],
    secrets: ["JIRA_TOKEN", "JIRA_SITE"],
    folders: [] as FolderRow[],
    hints: [],
    args: [],
    reads: [],
    online: false,
    wasOnline: false,
    info: [],
    onlineBlocked: null as string | null,
    userWritten: false,
    run: null,
  };
  const card = (result: string | null) => (
    <PaneCard command="skill_create" input={{}} result={result} chatId="chat-1" />
  );

  it("a review shows the place, every file in full, and a Save… only for a secret not stored", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    await mount(card(review()));
    expect(ipc.skillsReviewGet).toHaveBeenCalledWith("review-1", "chat-1");
    const text = container.textContent!;
    expect(text).toContain("Create skill");
    expect(text).toContain("Project · Projects/Sprints");
    expect(text).toContain("## Steps");
    expect(text).toContain("scripts/run.py");
    expect(text).toContain("print('hello')");
    expect(container.querySelector('[aria-label="Save JIRA_TOKEN"]')).not.toBeNull();
    expect(container.querySelector('[aria-label="Save JIRA_SITE"]')).toBeNull();
    // the card has no field for a value at all
    expect(container.querySelector("input[type=password], input[type=text]")).toBeNull();
    expect(text).toContain("The agent never sees these values");
  });

  it("a skill's run time shows on its card only when it is not the default", async () => {
    ipc.skillsReviewGet.mockResolvedValue({ ...preview, timeoutSecs: 600 });
    await mount(card(review()));
    expect(container.querySelector("[data-skill-card-timeout]")!.textContent).toBe(
      "Runs up to 10 min",
    );
    ipc.skillsReviewGet.mockResolvedValue({ ...preview, timeoutSecs: 90 });
    await remount(card(review({ reviewId: "review-2" })));
    expect(container.querySelector("[data-skill-card-timeout]")!.textContent).toBe(
      "Runs up to 90 s",
    );
    // an update that changes it says the time before it
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "update",
      timeoutSecs: 1800,
      wasTimeoutSecs: 30,
    });
    await remount(card(review({ reviewId: "review-4" })));
    expect(container.querySelector("[data-skill-card-timeout]")!.textContent).toBe(
      "Runs up to 30 min, was 30 s",
    );
    ipc.skillsReviewGet.mockResolvedValue(preview);
    await remount(card(review({ reviewId: "review-3" })));
    expect(container.querySelector("[data-skill-card-timeout]")).toBeNull();
  });

  it("asks for the stored names of the card's own chat: a secret granted only to another project shows Save…", async () => {
    // the app answers per project: JIRA_SITE is granted for chat P's project only
    ipc.skillsSecretNames.mockImplementation(async (chat: string | null) =>
      chat === "chat-P" ? ["JIRA_SITE"] : [],
    );
    ipc.skillsReviewGet.mockResolvedValue(preview);
    const inChat = (chat: string) => (
      <PaneCard command="skill_create" input={{}} result={review()} chatId={chat} />
    );
    await mount(inChat("chat-P"));
    expect(ipc.skillsSecretNames).toHaveBeenCalledWith("chat-P");
    expect(container.textContent).toContain("Already stored");
    expect(container.querySelector('[aria-label="Save JIRA_SITE"]')).toBeNull();
    await remount(inChat("chat-Q"));
    expect(ipc.skillsSecretNames).toHaveBeenCalledWith("chat-Q");
    expect(container.querySelector('[aria-label="Save JIRA_SITE"]')).not.toBeNull();
    expect(container.querySelector('[aria-label="Save JIRA_TOKEN"]')).not.toBeNull();
  });

  it("Save… opens the entry window for this chat, and says why when the chat refuses", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsOpenSecretEntry.mockResolvedValueOnce(undefined);
    await mount(card(review()));
    const save = () =>
      container.querySelector('[aria-label="Save JIRA_TOKEN"]') as HTMLButtonElement;
    await act(async () => save().click());
    expect(ipc.skillsOpenSecretEntry).toHaveBeenCalledWith("review-1", "JIRA_TOKEN", "chat-1");
    expect(container.querySelector('[role="alert"]')).toBeNull();
    ipc.skillsOpenSecretEntry.mockRejectedValueOnce(
      "EPERM: You already asked the user for 3 secrets",
    );
    await act(async () => save().click());
    expect(container.querySelector('[role="alert"]')!.textContent).toMatch(/^You already asked/);
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
  });

  it("Approve sends the answer with no value", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(card(review()));
    const btn = (t: string) =>
      [...container.querySelectorAll("button")].find(
        (b) => b.textContent === t,
      ) as HTMLButtonElement;
    await act(async () => btn("Approve").click());
    expect(ipc.skillsReviewAnswer).toHaveBeenCalledWith({
      id: "review-1",
      chat: "chat-1",
      allow: true,
      always: false,
      forChat: false,
      readOnly: [],
      offline: false,
    });
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain("Approved");
  });

  it("says the agent was told, or that the user must tell it when the chat is gone", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    const press = async (label: string) => {
      const b = [...container.querySelectorAll("button")].find(
        (x) => x.textContent === label,
      ) as HTMLButtonElement;
      await act(async () => b.click());
      return container.querySelector("[data-skill-review-done]")!.textContent;
    };
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(card(review()));
    expect(await press("Approve")).toBe("Approved. The agent was told.");
    useCardAnswers.setState({ answers: {} });
    await remount(card(review()));
    expect(await press("Deny")).toBe("Not approved. The agent was told.");
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: false });
    useCardAnswers.setState({ answers: {} });
    await remount(card(review()));
    expect(await press("Approve")).toBe(
      "Approved. Tell the agent to go on: it calls again and the change is made.",
    );
    useCardAnswers.setState({ answers: {} });
    await remount(card(review()));
    expect(await press("Deny")).toBe("Not approved. Nothing was written.");
  });

  it("a failed answer keeps the card open and says why", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsReviewAnswer.mockRejectedValue("the review is gone");
    await mount(card(review()));
    const approve = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Approve",
    ) as HTMLButtonElement;
    await act(async () => approve.click());
    expect(container.querySelector('[role="alert"]')!.textContent).toContain("gone");
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
  });

  it("Deny answers without a value and a review that is gone says so", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(card(review()));
    const deny = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Deny",
    ) as HTMLButtonElement;
    await act(async () => deny.click());
    expect(ipc.skillsReviewAnswer.mock.calls[0]![0]).toMatchObject({ allow: false, always: false });
    ipc.skillsReviewGet.mockRejectedValue("Not found: skill-review-gone");
    await remount(card(review({ reviewId: "review-2" })));
    expect(container.textContent).toContain("This review is gone");
  });

  it("a run's review shows the script and arguments, Approve is this run only and the dropdown remembers it, and has no field for a value", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      run: { reason: { kind: "secrets", names: ["JIRA_TOKEN", "API_KEY"] }, always: true },
      files: [{ path: "scripts/run.py", text: "print('go')" }],
      args: ["--dry-run"],
      reads: ["data/a.csv"],
      online: true,
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: true, told: true });
    await mount(
      <PaneCard
        command="skill_run"
        input={{}}
        result={review({ tool: "skill_run" })}
        chatId="chat-1"
      />,
    );
    const text = container.textContent!;
    expect(text).toContain("uses your secrets");
    expect(text).toContain("--dry-run");
    expect(container.querySelector("[data-skill-reads]")!.textContent).toContain("data/a.csv");
    expect(text).toContain("print('go')");
    expect(text).toContain("Uses the network");
    expect(container.querySelector("[data-skill-card-reason]")!.textContent).toBe(
      "jira-sprint uses your secrets JIRA_TOKEN, API_KEY: approve this run",
    );
    expect(container.querySelector('input[type="password"]')).toBeNull();
    // no tick any more: the dropdown remembers, Approve is this run only
    expect(container.querySelector('input[type="checkbox"]')).toBeNull();
    const approve = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Approve",
    ) as HTMLButtonElement;
    await act(async () => approve.click());
    expect(ipc.skillsReviewAnswer.mock.calls.at(-1)![0]).toMatchObject({
      allow: true,
      always: false,
      forChat: false,
    });
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain("Approved");
    // the dropdown's project item remembers (the native dialog asks, in the app)
    useCardAnswers.setState({ answers: {} });
    await remount(
      <PaneCard
        command="skill_run"
        input={{}}
        result={review({ tool: "skill_run" })}
        chatId="chat-1"
      />,
    );
    await act(async () =>
      container
        .querySelector<HTMLButtonElement>("[data-skill-approve-split] [aria-haspopup=menu]")!
        .click(),
    );
    const item = [...document.querySelectorAll<HTMLElement>("[role=menuitem]")].find((i) =>
      i.textContent?.startsWith("Allow for this project"),
    )!;
    await act(async () => item.click());
    expect(ipc.skillsReviewAnswer.mock.calls.at(-1)![0]).toMatchObject({
      allow: true,
      always: true,
      forChat: false,
    });
  });

  it("a run's card leads with the name and arguments; the reads, folders, files and secrets are behind a closed spoiler (ADR 2026-12-13)", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      run: { reason: { kind: "secrets", names: ["JIRA_TOKEN"] }, always: true },
      files: [{ path: "scripts/run.py", text: "print('go')", change: "shown" }],
      folders: [folderRow("~/.aws")],
      args: ["--dry-run"],
      reads: ["data/a.csv"],
    });
    await mount(
      <PaneCard
        command="skill_run"
        input={{}}
        result={review({ tool: "skill_run" })}
        chatId="chat-1"
      />,
    );
    const details = container.querySelector<HTMLDetailsElement>("[data-skill-card-details]")!;
    expect(details).not.toBeNull();
    expect(details.open).toBe(false);
    expect(details.querySelector("summary")!.textContent).toContain("secrets and folders");
    // the name and the arguments are outside it; the details are inside it
    const argsPre = [...container.querySelectorAll("pre")].find((p) =>
      p.textContent?.includes("--dry-run"),
    )!;
    expect(argsPre).not.toBeNull();
    expect(details.contains(argsPre)).toBe(false);
    expect(details.contains(container.querySelector("[data-skill-reads]"))).toBe(true);
    expect(details.contains(container.querySelector("[data-skill-card-folders]"))).toBe(true);
    expect(details.contains(container.querySelector("[data-review-file]"))).toBe(true);
    expect(details.contains(container.querySelector("[data-skill-card-secrets]"))).toBe(true);
    // a write's card shows its files where they are: no spoiler
    ipc.skillsReviewGet.mockResolvedValue(preview);
    await remount(card(review()));
    expect(container.querySelector("[data-skill-card-details]")).toBeNull();
    expect(container.textContent).toContain("## Steps");
  });

  it("a changed skill's card says so and offers no remember; neither does a skill whose files cannot be hashed", async () => {
    const mountRun = async (run: unknown) => {
      ipc.skillsReviewGet.mockResolvedValue({ ...preview, kind: "run", run, args: [] });
      await remount(
        <SkillToolCard
          command="skill_run"
          input={{}}
          result={review({ tool: "skill_run" })}
          chatId={null}
        />,
      );
    };
    await mountRun({ reason: { kind: "changed" }, always: false });
    expect(container.querySelector("[data-skill-card-reason]")!.textContent).toBe(
      "jira-sprint changed since you approved it",
    );
    expect(container.querySelector("[data-skill-allow-once]")).toBeNull();
    await mountRun({ reason: { kind: "unapproved" }, always: false });
    expect(container.querySelector("[data-skill-card-reason]")!.textContent).toBe(
      "jira-sprint isn't approved yet",
    );
    await mountRun({ reason: { kind: "secrets", names: ["A"] }, always: false });
    expect(container.querySelector("[data-skill-card-reason]")!.textContent).toContain(
      "uses your secrets A",
    );
    expect(container.querySelector("[data-skill-allow-once]")).toBeNull();
  });

  describe("a guarded skill's card, on every route (ADR 2026-12-09, extended 2026-12-13)", () => {
    const shellCard = {
      reason: { kind: "secrets", names: ["JIRA_TOKEN"] },
      always: true,
    };
    const mountShell = async () => {
      ipc.skillsReviewGet.mockResolvedValue({ ...preview, kind: "run", run: shellCard, args: [] });
      ipc.skillsReviewAnswer.mockResolvedValue({
        recorded: false,
        notSaved: false,
        forChat: false,
        told: true,
      });
      await remount(
        <PaneCard
          command="skill_run"
          input={{}}
          result={review({ tool: "skill_run" })}
          chatId="chat-1"
        />,
      );
    };
    const chevron = () =>
      container.querySelector<HTMLButtonElement>(
        "[data-skill-approve-split] [aria-haspopup=menu]",
      )!;
    const items = () => [...document.querySelectorAll<HTMLElement>("[role=menuitem]")];
    const lastAnswer = () => ipc.skillsReviewAnswer.mock.calls.at(-1)![0];

    // a run that reads the whole vault and can send it out is remembered like any guarded
    // skill (chat or project, until its files change) since the 2026-12-13 addendum
    const mountVault = async () => {
      ipc.skillsReviewGet.mockResolvedValue({
        ...preview,
        kind: "run",
        run: { reason: { kind: "vault" }, always: true },
        online: true,
        args: [],
      });
      ipc.skillsReviewAnswer.mockResolvedValue({
        recorded: false,
        notSaved: false,
        forChat: false,
        told: true,
      });
      await remount(
        <PaneCard
          command="skill_run"
          input={{}}
          result={review({ tool: "skill_run" })}
          chatId="chat-1"
        />,
      );
    };

    it("a run that reads the whole vault offers the chat and the project", async () => {
      await mountVault();
      expect(container.querySelector("[data-skill-card-reason]")!.textContent).toBe(
        "jira-sprint reads your whole vault and uses the network: approve this run",
      );
      await act(async () => chevron().click());
      expect(items().map((i) => i.textContent)).toEqual([
        "Allow for this chat",
        "Allow for this project",
      ]);
    });

    it("a run that reads the whole vault offers Allow for this chat on the agent's route too (ADR 2026-12-13)", async () => {
      await mountVault();
      expect(container.querySelector("[data-skill-approve-split]")).not.toBeNull();
      expect(container.querySelector("[data-skill-remember-hint]")!.textContent).toContain(
        "Allow for this chat or this project remembers this skill",
      );
      const approve = [...container.querySelectorAll("button")].find(
        (b) => b.textContent === "Approve",
      ) as HTMLButtonElement;
      await act(async () => approve.click());
      expect(lastAnswer()).toMatchObject({ allow: true, always: false, forChat: false });
      useCardAnswers.setState({ answers: {} });
      await mountVault();
      await act(async () => chevron().click());
      expect(items().map((i) => i.textContent)).toEqual([
        "Allow for this chat",
        "Allow for this project",
      ]);
      await act(async () => items()[0]!.click());
      expect(lastAnswer()).toMatchObject({ allow: true, always: false, forChat: true });
    });

    it("is a split button: Approve is this run only, the dropdown has the chat and the project, and no Allow once button", async () => {
      await mountShell();
      expect(container.querySelector("[data-skill-allow-once]")).toBeNull();
      expect(container.querySelector("[data-skill-remember-hint]")!.textContent).toContain(
        "Allow for this chat or this project remembers this skill",
      );
      const approve = [...container.querySelectorAll("button")].find(
        (b) => b.textContent === "Approve",
      ) as HTMLButtonElement;
      await act(async () => approve.click());
      expect(lastAnswer()).toMatchObject({ allow: true, always: false, forChat: false });
      expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
        "Approved",
      );
    });

    it("the dropdown holds Allow for this chat and Allow for this project, each saying who can use it, by mouse", async () => {
      await mountShell();
      expect(items()).toEqual([]);
      await act(async () => chevron().click());
      expect(items().map((i) => i.textContent)).toEqual([
        "Allow for this chat",
        "Allow for this project",
      ]);
      expect(
        [...document.querySelectorAll("[data-row-menu-note]")].map((n) => n.textContent),
      ).toEqual([
        "Programs the agent's shell starts in this chat can use it too.",
        "Programs the agent's shell starts can use it until the skill's files change.",
      ]);
      ipc.skillsReviewAnswer.mockResolvedValue({
        recorded: false,
        notSaved: false,
        forChat: true,
        told: true,
      });
      await act(async () => items()[0]!.click());
      expect(lastAnswer()).toMatchObject({ allow: true, always: false, forChat: true });
      expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
        "Allowed for this chat",
      );
      // the project: the keychain's allowance, behind the native dialog
      useCardAnswers.setState({ answers: {} });
      await mountShell();
      ipc.skillsReviewAnswer.mockResolvedValue({
        recorded: true,
        notSaved: false,
        forChat: false,
        told: true,
      });
      await act(async () => chevron().click());
      await act(async () => items()[1]!.click());
      expect(lastAnswer()).toMatchObject({ allow: true, always: true, forChat: false });
      expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
        "Approved",
      );
    });

    it("says the same on a folders-only skill's card, never 'secrets'", async () => {
      ipc.skillsReviewGet.mockResolvedValue({
        ...preview,
        kind: "run",
        secrets: [],
        folders: [folderRow("~/.aws")],
        run: { reason: { kind: "folders" }, always: true },
        args: [],
      });
      await remount(
        <PaneCard
          command="skill_run"
          input={{}}
          result={review({ tool: "skill_run" })}
          chatId="chat-1"
        />,
      );
      await act(async () => chevron().click());
      const notes = [...document.querySelectorAll("[data-row-menu-note]")].map(
        (n) => n.textContent,
      );
      expect(notes).toHaveLength(2);
      expect(notes.join(" ")).not.toMatch(/secret/i);
    });

    it("works from the keyboard: the menu takes focus, arrows move it, Enter (a click on the focused item) picks, Escape closes without answering", async () => {
      await mountShell();
      ipc.skillsReviewAnswer.mockClear();
      await act(async () => chevron().click());
      const key = (el: Element, k: string) =>
        el.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true }));
      expect(document.activeElement).toBe(items()[0]);
      await act(async () => key(document.activeElement!, "Escape"));
      expect(items()).toEqual([]);
      expect(ipc.skillsReviewAnswer).not.toHaveBeenCalled();
      await act(async () => chevron().click());
      await act(async () => key(document.activeElement!, "ArrowDown"));
      expect(document.activeElement?.textContent).toContain("Allow for this project");
      // a button answers Enter with a click
      await act(async () => (document.activeElement as HTMLElement).click());
      expect(lastAnswer()).toMatchObject({ allow: true, always: true, forChat: false });
    });

    it("says it was allowed once when the dialog was declined, and Deny is unchanged", async () => {
      await mountShell();
      await act(async () => chevron().click());
      await act(async () => items()[0]!.click());
      expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
        "Allowed once",
      );
      useCardAnswers.setState({ answers: {} });
      await mountShell();
      const deny = [...container.querySelectorAll("button")].find(
        (b) => b.textContent === "Deny",
      ) as HTMLButtonElement;
      await act(async () => deny.click());
      expect(lastAnswer()).toMatchObject({ allow: false, always: false, forChat: false });
    });

    it("an unguarded skill's card is unchanged: no split button", async () => {
      ipc.skillsReviewGet.mockResolvedValue({
        ...preview,
        kind: "run",
        run: { reason: { kind: "unapproved" }, always: false },
        args: [],
      });
      await remount(
        <PaneCard
          command="skill_run"
          input={{}}
          result={review({ tool: "skill_run" })}
          chatId="chat-1"
        />,
      );
      expect(container.querySelector("[data-skill-approve-split]")).toBeNull();
      expect(container.querySelector("[data-skill-allow-once]")).toBeNull();
    });
  });

  it("a skill with folders shows a row for each with its mode, the keys sentence and a remembered approval (ADR 2026-12-04, 2026-12-08)", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      secrets: [],
      folders: [folderRow("~/.aws"), folderRow("~/.aws/sso/cache", "readWrite")],
      run: { reason: { kind: "folders" }, always: true },
      args: [],
      online: false,
    });
    await mount(
      <PaneCard command="skill_run" input={{}} result={review({ tool: "skill_run" })} chatId="c" />,
    );
    expect(container.querySelector("[data-skill-card-reason]")!.textContent).toBe(
      "jira-sprint reads folders of your home folder: approve this run",
    );
    const rows = [...container.querySelectorAll("[data-folder-grant]")].map((r) => [
      r.querySelector("code")!.textContent,
      r.querySelector("[data-folder-grant-mode]")?.textContent ?? "picker",
    ]);
    expect(rows).toEqual([
      ["~/.aws", "read-only"],
      ["~/.aws/sso/cache", "picker"],
    ]);
    expect(container.querySelector("[data-folder-grants-keys]")!.textContent).toBe(
      "The script can read every file in these folders, keys included; Writer can't hide them from its output.",
    );
    // no secret rows, and approving can be remembered from the split button's dropdown
    expect(container.querySelector("[data-skill-card-secrets]")).toBeNull();
    expect(container.querySelector("[data-skill-approve-split]")).not.toBeNull();
  });

  it("the answer carries the folders the user made read-only, and Allow writing here frees a pending row (ADR 2026-12-04)", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      secrets: [],
      folders: [
        folderRow("~/.aws/sso/cache", "readWrite"),
        folderRow("~/plain", "readWrite", { writePending: true }),
      ],
      run: { reason: { kind: "folders" }, always: true },
      args: [],
      online: false,
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(
      <PaneCard command="skill_run" input={{}} result={review({ tool: "skill_run" })} chatId="c" />,
    );
    // the pending row starts Read-only and asks to write
    expect(container.querySelector("[data-folder-asked-to-write]")).not.toBeNull();
    const approve = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Approve"),
    )!;
    await act(async () => approve.click());
    expect(ipc.skillsReviewAnswer).toHaveBeenLastCalledWith(
      expect.objectContaining({ allow: true, readOnly: ["~/plain"] }),
    );
  });

  const press = async (label: string) => {
    const b = [...container.querySelectorAll("button")].find(
      (x) => x.textContent === label,
    ) as HTMLButtonElement;
    await act(async () => b.click());
  };

  it("a skill that asks for the network says so, lets the user refuse it, and the answer carries the refusal", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      secrets: [],
      online: true,
      onlineBlocked: "Online runs are off in Settings > Agent",
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(card(review()));
    const lines = () => container.querySelectorAll("[data-skill-card-network]");
    expect(container.querySelector("[data-skill-network-state]")!.textContent).toBe(
      "Uses the network",
    );
    // the one place a write card states the network
    expect(lines()).toHaveLength(1);
    expect((container.textContent!.match(/uses the network/gi) ?? []).length).toBe(1);
    expect(container.querySelector("[data-skill-network-blocked]")!.textContent).toBe(
      "Online runs are off in Settings > Agent",
    );
    // allowed by default: the answer does not refuse
    const allow = container.querySelector('[data-skill-network-option="allow"]')!;
    expect(allow.getAttribute("aria-checked")).toBe("true");
    await press("Offline");
    expect(container.querySelector("[data-skill-network-state]")!.textContent).toBe(
      "Won't use the network",
    );
    expect(container.textContent).not.toMatch(/uses the network/i);
    await press("Approve");
    expect(ipc.skillsReviewAnswer).toHaveBeenLastCalledWith(
      expect.objectContaining({ allow: true, offline: true }),
    );
  });

  it("a refused card never sends a refusal of the network, and an update that drops it says so", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "update",
      secrets: [],
      online: false,
      wasOnline: true,
      info: [],
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(card(review({ tool: "skill_update" })));
    expect(container.querySelector("[data-skill-network-state]")!.textContent).toBe(
      "No longer uses the network",
    );
    // nothing to choose when it no longer asks
    expect(container.querySelector("[data-skill-network-option]")).toBeNull();
    await press("Deny");
    expect(ipc.skillsReviewAnswer).toHaveBeenLastCalledWith(
      expect.objectContaining({ allow: false, offline: false }),
    );
  });

  it("a skill that does not touch the network has no network row", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    await mount(card(review()));
    expect(container.querySelector("[data-skill-card-network]")).toBeNull();
  });

  it("an information row shows on the card and is not a folder the user picks", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      info: [folderRow("This chat's temp folder", "readWrite")],
    });
    await mount(card(review()));
    const info = container.querySelector("[data-skill-card-info]")!;
    expect(info.textContent).toContain("temp folder");
    expect(container.querySelector("[data-skill-card-folders]")).toBeNull();
  });

  it("a created skill that asks for folders shows the picker and the answer carries the stricter mode", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      secrets: [],
      folders: [folderRow("~/.aws/sso/cache", "readWrite"), folderRow("~/.kube")],
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(card(review()));
    expect(container.querySelector("[data-skill-card-folders]")!.textContent).toContain(
      "Folders this skill asks for",
    );
    expect(container.querySelectorAll("[data-folder-grant]")).toHaveLength(2);
    // the cache asked to write and may: the user makes it Read-only
    const group = container.querySelector('[role="radiogroup"]')!;
    await act(async () =>
      group.querySelector<HTMLButtonElement>('[data-folder-mode-option="read"]')!.click(),
    );
    const approve = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Approve"),
    )!;
    await act(async () => approve.click());
    expect(ipc.skillsReviewAnswer).toHaveBeenLastCalledWith(
      expect.objectContaining({ allow: true, readOnly: ["~/.aws/sso/cache"] }),
    );
  });

  it("says Allowed once when the native dialog did not confirm remembering", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      run: { reason: { kind: "secrets", names: ["A"] }, always: true },
      args: [],
      online: false,
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, told: true });
    await mount(
      <PaneCard command="skill_run" input={{}} result={review({ tool: "skill_run" })} chatId="c" />,
    );
    // remembering is asked for from the dropdown now; declining its dialog allows this run once
    await act(async () =>
      container
        .querySelector<HTMLButtonElement>("[data-skill-approve-split] [aria-haspopup=menu]")!
        .click(),
    );
    const item = [...document.querySelectorAll<HTMLElement>("[role=menuitem]")].find((i) =>
      i.textContent?.startsWith("Allow for this project"),
    )!;
    await act(async () => item.click());
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
      "Allowed once",
    );
  });

  it("says so when the approval could not be saved, and tells Approve from Allow once", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      run: { reason: { kind: "secrets", names: ["A"] }, always: true },
      args: [],
      online: false,
    });
    ipc.skillsReviewAnswer.mockResolvedValue({ recorded: false, notSaved: true, told: true });
    await mount(
      <PaneCard command="skill_run" input={{}} result={review({ tool: "skill_run" })} chatId="c" />,
    );
    expect(container.querySelector("[data-skill-remember-hint]")!.textContent).toContain(
      "Allow for this chat or this project remembers this skill",
    );
    const approve = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Approve",
    ) as HTMLButtonElement;
    await act(async () => approve.click());
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
      "could not be saved",
    );
  });

  it("Skill created reads the folder from the structured outcome, with Open, Switch off and Delete", async () => {
    const written = RESULT(
      {
        status: "written",
        tool: "skill_create",
        name: "jira-sprint",
        place: "Projects/Sprints",
        folder: "Projects/Sprints/.agents/skills/jira-sprint",
      },
      "Some prose that says nothing the card reads",
    );
    await mount(card(written));
    const created = container.querySelector("[data-skill-created]")!;
    expect(created.textContent).toContain("jira-sprint");
    const btn = (t: string) =>
      [...created.querySelectorAll("button")].find((b) => b.textContent === t) as HTMLButtonElement;
    await act(async () => btn("Open").click());
    expect(navigateToFile).toHaveBeenCalledWith(
      "/vault/Projects/Sprints/.agents/skills/jira-sprint/SKILL.md",
      "new-tab-active",
    );
    // a failure is said on the card, and a missing vault is not silent
    navigateToFile.mockRejectedValue(new Error("it is gone"));
    await act(async () => btn("Open").click());
    await flush();
    expect(created.querySelector('[role="alert"]')!.textContent).toContain("it is gone");
    await act(async () => useWorkspaceStore.setState({ root: null }));
    await act(async () => btn("Open").click());
    await flush();
    expect(created.querySelector('[role="alert"]')!.textContent).toContain("No vault is open");
    await act(async () => useWorkspaceStore.setState({ root: "/vault" }));
    await act(async () => btn("Switch off").click());
    expect(ipc.skillsSetEnabled).toHaveBeenCalledWith(
      "project",
      "Projects/Sprints/.agents/skills/jira-sprint",
      "jira-sprint",
      false,
    );
    ipc.skillsDelete.mockResolvedValue(undefined);
  });

  it("shows nothing for a result without an outcome, a run that ran, or a call still running", async () => {
    await mount(card("Created skill x in vault (.agents/skills/x/)."));
    expect(container.innerHTML).toBe("");
    await mount(card(RESULT({ status: "ran", tool: "skill_run", name: "x", place: "vault" })));
    expect(container.innerHTML).toBe("");
    await mount(card(null));
    expect(container.innerHTML).toBe("");
  });
});
