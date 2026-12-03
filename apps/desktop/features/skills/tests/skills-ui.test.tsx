// The page, the form and the agent's card, over a mocked IPC. The rules are Rust's; these tests hold
// what the UI does with the answers: the switches go through the one command, an invalid skill says
// why, the form shows the validator's findings and only Create sends a typed value, the card shows
// every file in full and a secret value goes to the answer command and to nothing else.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
const navigateToFile = vi.fn();
vi.mock("@/lib/link-activation", () => ({ openPath: (p: string) => navigateToFile(p) }));
vi.mock("@/lib/tauri", () => ({ revealInFileManager: vi.fn() }));

const ipc = vi.hoisted(() => ({
  skillsInventory: vi.fn(),
  skillsCheck: vi.fn(),
  skillsCreate: vi.fn(),
  skillsSetEnabled: vi.fn(),
  skillsDelete: vi.fn(),
  skillsMoveToAgents: vi.fn(),
  skillsSecretNames: vi.fn(),
  skillsReviewGet: vi.fn(),
  skillsReviewAnswer: vi.fn(),
  skillsAllowances: vi.fn(),
  skillsAllowanceRevoke: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);

import { useSettingsStore } from "@/stores/settings-store";
import type { DiskSkill, SkillRow } from "../web/ipc";
import { NewSkillForm } from "../web/components/new-skill-form";
import { SkillToolCard } from "../web/components/skill-cards";
import { SkillsSection } from "../web/components/skills-section";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SENTINEL = "s3cr3t-SENTINEL-value";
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
  secrets: [],
  hasScripts: true,
  agentMade: false,
  ...over,
});
const row = (over: Partial<DiskSkill>, owner: string | null = null): SkillRow => ({
  skill: skill(over),
  owner,
});

const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))));
async function mount(node: React.ReactNode) {
  await act(async () => root.render(node));
  await flush();
}
const type = async (el: HTMLInputElement | HTMLTextAreaElement, value: string) => {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement : HTMLInputElement;
  await act(async () => {
    Object.getOwnPropertyDescriptor(proto.prototype, "value")!.set!.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

beforeEach(() => {
  vi.clearAllMocks();
  useSettingsStore.setState({ settings: {} });
  ipc.skillsCheck.mockResolvedValue({ findings: [], limits: LIMITS });
  ipc.skillsSecretNames.mockResolvedValue(["JIRA_SITE"]);
  ipc.skillsSetEnabled.mockResolvedValue(undefined);
  ipc.skillsAllowances.mockResolvedValue([]);
  ipc.skillsAllowanceRevoke.mockResolvedValue(undefined);
  ipc.skillsMoveToAgents.mockResolvedValue(".agents/skills/b");
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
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
    expect((native.querySelector('[role="switch"]') as HTMLButtonElement).disabled).toBe(true);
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

  it("the warning of a .claude skill moves it to .agents", async () => {
    ipc.skillsInventory.mockResolvedValue(inventory);
    await mount(<SkillsSection />);
    const link = [...container.querySelectorAll('[data-skill="book-notes"] button')].find(
      (b) => b.textContent === "Move to .agents",
    )!;
    await act(async () => (link as HTMLButtonElement).click());
    expect(ipc.skillsMoveToAgents).toHaveBeenCalledWith(".claude/skills/book-notes");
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

describe("Settings > Agent > Skills, allowed to run", () => {
  const allowed = [
    { key: "k1", skill: "jira-sprint", project: "Projects/Sprints", folder: "x" },
    { key: "k2", skill: "tidy", project: "", folder: "y" },
  ];

  it("lists each skill with its project and revokes one", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    ipc.skillsAllowances.mockResolvedValueOnce(allowed).mockResolvedValueOnce([allowed[1]!]);
    await mount(<SkillsSection />);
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

  it("shows nothing while no skill is allowed", async () => {
    ipc.skillsInventory.mockResolvedValue({ projects: [], rows: [] });
    await mount(<SkillsSection />);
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

  it("Create sends the typed value of a secret that is not stored, none for one that is, then opens SKILL.md", async () => {
    ipc.skillsCreate.mockResolvedValue({
      path: ".agents/skills/jira-sprint/SKILL.md",
      dir: ".agents/skills/jira-sprint",
    });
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
    await type(
      container.querySelector('[aria-label="Value of JIRA_TOKEN"]') as HTMLInputElement,
      SENTINEL,
    );
    await act(async () => (add as HTMLButtonElement).click());
    await type(
      container.querySelectorAll('[aria-label="Secret name"]')[1] as HTMLInputElement,
      "jira_site",
    );
    // JIRA_SITE is already stored: its row says so and has no field
    expect(container.textContent).toContain("Already stored · granted to Agent");
    await act(async () =>
      container
        .querySelector("form")!
        .dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })),
    );
    await flush();
    expect(ipc.skillsCreate).toHaveBeenCalledTimes(1);
    const form = ipc.skillsCreate.mock.calls[0]![0];
    expect(form.secrets).toEqual([
      { name: "JIRA_TOKEN", value: SENTINEL },
      { name: "JIRA_SITE", value: null },
    ]);
    // the value is in no check request (those run on every keystroke): the check takes names only
    expect(JSON.stringify(ipc.skillsCheck.mock.calls)).not.toContain(SENTINEL);
    await act(async () => void (await new Promise((r) => setTimeout(r, 260))));
    expect(ipc.skillsCheck.mock.calls.at(-1)![0].secrets).toEqual(["JIRA_TOKEN", "JIRA_SITE"]);
    expect(navigateToFile).toHaveBeenCalledWith(".agents/skills/jira-sprint/SKILL.md");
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
    hints: [],
    args: [],
    reads: [],
    online: false,
    userWritten: false,
  };
  const card = (result: string | null) => (
    <SkillToolCard command="skill_create" input={{}} result={result} chatId="chat-1" />
  );

  it("a review shows the place, every file in full, and a field only for a secret not stored", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    await mount(card(review()));
    expect(ipc.skillsReviewGet).toHaveBeenCalledWith("review-1");
    const text = container.textContent!;
    expect(text).toContain("Create skill");
    expect(text).toContain("Project · Projects/Sprints");
    expect(text).toContain("## Steps");
    expect(text).toContain("scripts/run.py");
    expect(text).toContain("print('hello')");
    expect(container.querySelector('[aria-label="Value of JIRA_TOKEN"]')).not.toBeNull();
    expect(container.querySelector('[aria-label="Value of JIRA_SITE"]')).toBeNull();
    expect(text).toContain("The agent never sees these values");
  });

  it("Approve sends the typed value with the answer and nothing else carries it", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsReviewAnswer.mockResolvedValue(undefined);
    await mount(card(review()));
    await type(
      container.querySelector('[aria-label="Value of JIRA_TOKEN"]') as HTMLInputElement,
      SENTINEL,
    );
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
      secrets: [{ name: "JIRA_TOKEN", value: SENTINEL }],
    });
    expect(container.textContent).not.toContain(SENTINEL);
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain("Approved");
  });

  it("a failed answer keeps the card open and names the secret, not the value", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsReviewAnswer.mockRejectedValue("JIRA_TOKEN was not stored");
    await mount(card(review()));
    await type(
      container.querySelector('[aria-label="Value of JIRA_TOKEN"]') as HTMLInputElement,
      SENTINEL,
    );
    const approve = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Approve",
    ) as HTMLButtonElement;
    await act(async () => approve.click());
    expect(container.querySelector('[role="alert"]')!.textContent).toContain("was not stored");
    expect(container.textContent).not.toContain(SENTINEL);
    expect(container.querySelector("[data-skill-card]")).not.toBeNull();
  });

  it("Deny answers without a value and a review that is gone says so", async () => {
    ipc.skillsReviewGet.mockResolvedValue(preview);
    ipc.skillsReviewAnswer.mockResolvedValue(undefined);
    await mount(card(review()));
    await type(
      container.querySelector('[aria-label="Value of JIRA_TOKEN"]') as HTMLInputElement,
      SENTINEL,
    );
    const deny = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Deny",
    ) as HTMLButtonElement;
    await act(async () => deny.click());
    expect(ipc.skillsReviewAnswer.mock.calls[0]![0]).toMatchObject({ allow: false, always: false });
    ipc.skillsReviewGet.mockRejectedValue("gone");
    await mount(card(review({ reviewId: "review-2" })));
    expect(container.textContent).toContain("This review is gone");
  });

  it("a run's review shows the script and arguments, offers Always allow and has no field for a value", async () => {
    ipc.skillsReviewGet.mockResolvedValue({
      ...preview,
      kind: "run",
      files: [{ path: "scripts/run.py", text: "print('go')" }],
      args: ["--dry-run"],
      reads: ["data/a.csv"],
      online: true,
    });
    ipc.skillsReviewAnswer.mockResolvedValue(true);
    await mount(
      <SkillToolCard
        command="skill_run"
        input={{}}
        result={review({ tool: "skill_run" })}
        chatId={null}
      />,
    );
    const text = container.textContent!;
    expect(text).toContain("Run skill script");
    expect(text).toContain("--dry-run");
    expect(container.querySelector("[data-skill-reads]")!.textContent).toContain("data/a.csv");
    expect(text).toContain("print('go')");
    expect(text).toContain("Uses the network");
    expect(container.querySelector('input[type="password"]')).toBeNull();
    const always = container.querySelector('input[type="checkbox"]') as HTMLInputElement;
    await act(async () => always.click());
    const approve = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Approve",
    ) as HTMLButtonElement;
    await act(async () => approve.click());
    expect(ipc.skillsReviewAnswer.mock.calls.at(-1)![0]).toMatchObject({
      allow: true,
      always: true,
      secrets: [],
    });
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain("Approved");
  });

  it("says Allowed once when the native dialog did not confirm Always allow", async () => {
    ipc.skillsReviewGet.mockResolvedValue({ ...preview, kind: "run", args: [], online: false });
    ipc.skillsReviewAnswer.mockResolvedValue(false);
    await mount(
      <SkillToolCard
        command="skill_run"
        input={{}}
        result={review({ tool: "skill_run" })}
        chatId="c"
      />,
    );
    await act(async () =>
      (container.querySelector('input[type="checkbox"]') as HTMLInputElement).click(),
    );
    const approve = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Approve",
    ) as HTMLButtonElement;
    await act(async () => approve.click());
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toContain(
      "Allowed once",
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
      "Projects/Sprints/.agents/skills/jira-sprint/SKILL.md",
    );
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
