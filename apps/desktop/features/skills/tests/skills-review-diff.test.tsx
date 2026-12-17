// The review card's files: an update shows each changed file as a diff against the disk (only the
// changed hunks, the rest folded) and the unchanged ones by name; a create shows each file as
// plain text; both in syntax colour from the Code files feature's `code-files.highlight` service,
// and plain (still diffed) with that feature off. What is approved stays the planned text of every
// file: the Rust twin (`write::tests::an_update_card_is_a_diff_and_the_approval_still_covers_the_whole_text`)
// pins that the digest covers it whatever the view shows.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), convertFileSrc: (p: string) => p }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@/lib/link-activation", () => ({ openPath: vi.fn() }));
const ipc = vi.hoisted(() => ({
  skillsReviewGet: vi.fn(),
  skillsReviewAnswer: vi.fn(),
  skillsSecretNames: vi.fn(async () => []),
  skillsOpenSecretEntry: vi.fn(),
  skillsSetEnabled: vi.fn(),
  skillsDelete: vi.fn(),
}));
vi.mock("../web/ipc", () => ipc);

import { tags } from "@lezer/highlight";
import { createFeatureHost } from "@/lib/features/registry";
import { generalHighlightStyle } from "@/lib/prosemark-core/syntaxHighlighting";
import { codeExtraHighlightStyle } from "@features/code-files/web/lib/code-highlight-style";
import { lineHighlighter } from "@features/code-files/web/lib/highlight";
import codeFiles from "@features/code-files/web";
import { SkillToolCard } from "../web/components/skill-cards";
import { DATA_WRITES_LINE } from "../web/lib/allow-notes";
import type { DiffRow, ReviewFile } from "../web/bindings";
import type { Preview } from "../web/ipc";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const host = createFeatureHost({ onError: () => {} });
let container: HTMLElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  ipc.skillsSecretNames.mockResolvedValue([]);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  for (const id of host.list()) await host.unregister(id);
});

const RESULT = `waiting\nwriter-skill ${JSON.stringify({
  status: "review",
  tool: "skill_update",
  name: "tidy",
  place: "vault",
  reviewId: "r1",
})}`;

const ctx = (n: number, from: number): DiffRow[] =>
  Array.from({ length: n }, (_, i) => ({
    kind: "context" as const,
    oldLine: from + i,
    newLine: from + i,
    text: `line ${from + i}`,
  }));

const PY_ROWS: DiffRow[] = [
  ...ctx(12, 1),
  { kind: "del", oldLine: 13, newLine: null, text: "def old():" },
  { kind: "add", oldLine: null, newLine: 13, text: "def fresh():" },
  { kind: "add", oldLine: null, newLine: 14, text: '    return "x"' },
  ...ctx(12, 14),
];

const changedPy: ReviewFile = {
  path: "scripts/misnomers.py",
  text: "(planned text)",
  change: "changed",
  note: null,
  diff: {
    rows: PY_ROWS,
    truncated: false,
    added: 2,
    removed: 1,
    formattingOnly: false,
    rendered: null,
  },
};
const sameFile: ReviewFile = {
  path: "scripts/untouched.py",
  text: "print('never shown')",
  change: "unchanged",
  note: null,
  diff: null,
};

const preview = (kind: "create" | "update", files: ReviewFile[]): Preview => ({
  kind,
  tool: kind === "update" ? "skill_update" : "skill_create",
  name: "tidy",
  place: "vault",
  folder: ".agents/skills/tidy",
  files,
  secrets: [],
  folders: [],
  hints: [],
  args: [],
  reads: [],
  online: false,
  wasOnline: false,
  info: [],
  onlineBlocked: null,
  userWritten: false,
  run: null,
});

async function show(p: Preview) {
  ipc.skillsReviewGet.mockResolvedValue(p);
  await act(async () =>
    root.render(
      <SkillToolCard
        command="skill_update"
        input={{}}
        result={RESULT}
        chatId="chat-1"
        pinned
        waitKey="r1"
      />,
    ),
  );
  await act(async () => void (await new Promise((r) => setTimeout(r, 0))));
}

/** The selector of the editor's own class for a tag: the card colours with the editor's styles. */
const editorClass = (
  style: typeof generalHighlightStyle,
  tag: Parameters<typeof style.style>[0][number],
) => `[class~="${style.style([tag])!.split(" ")[0]}"]`;
const KEYWORD = editorClass(generalHighlightStyle, tags.keyword);
const STRING = editorClass(generalHighlightStyle, tags.string);
const HEADING = editorClass(codeExtraHighlightStyle, tags.heading);

/** Waits for the lazy parsers: the highlight lands after the first paint. */
async function until(test: () => boolean) {
  for (let i = 0; i < 100 && !test(); i++) {
    await act(async () => void (await new Promise((r) => setTimeout(r, 20))));
  }
}

describe("an update", () => {
  it("shows a diff with only the changed hunks, the rest folded, and lists unchanged files by name", async () => {
    await show(preview("update", [changedPy, sameFile]));
    expect(container.querySelector("[data-diff]")).not.toBeNull();
    const rows = (k: string) => container.querySelectorAll(`[data-diff-row="${k}"]`).length;
    expect(rows("add")).toBe(2);
    expect(rows("del")).toBe(1);
    // 24 unchanged lines, 3 of context kept on each side of the change
    expect(rows("context")).toBe(6);
    expect(container.textContent).toContain("Show 9 lines");
    expect(container.textContent).not.toContain("line 1\n");
    const unchanged = container.querySelector("[data-review-unchanged]")!;
    expect(unchanged.textContent).toContain("scripts/untouched.py");
    expect(container.textContent).not.toContain("never shown");
    expect(container.textContent).not.toContain("(planned text)");
  });

  it("made by a script, says so and offers the source behind a closed disclosure (ADR 2026-12-16)", async () => {
    await show({ ...preview("update", [changedPy]), script: "print('the update')\n" });
    const made = container.querySelector<HTMLDetailsElement>("[data-review-script]")!;
    expect(made).not.toBeNull();
    expect(made.open).toBe(false);
    expect(made.querySelector("summary")!.textContent).toBe("Made by a script");
    expect(made.textContent).toContain("print('the update')");
    // the diff of the result is the card, as for any update
    expect(container.querySelector("[data-diff]")).not.toBeNull();
  });

  it("an update given as texts or edits has no script line", async () => {
    await show(preview("update", [changedPy]));
    expect(container.querySelector("[data-review-script]")).toBeNull();
  });

  it("colours the diff by the file's language: .py and .md", async () => {
    host.register(codeFiles);
    const md: ReviewFile = {
      path: "SKILL.md",
      text: "(planned)",
      change: "changed",
      note: null,
      diff: {
        rows: [
          { kind: "del", oldLine: 1, newLine: null, text: "# Old" },
          { kind: "add", oldLine: null, newLine: 1, text: "# Tidy up" },
        ],
        truncated: false,
        added: 1,
        removed: 1,
        formattingOnly: false,
        rendered: null,
      },
    };
    await show(preview("update", [md, changedPy]));
    await until(
      () => container.querySelector(`[aria-label="Changes to SKILL.md"] ${HEADING}`) !== null,
    );
    expect(container.querySelector(`[aria-label="Changes to SKILL.md"] ${HEADING}`)).not.toBeNull();
    await until(
      () =>
        container.querySelector('[aria-label="Changes to scripts/misnomers.py"] .tok-keyword') !==
        null,
    );
    const py = container.querySelector('[aria-label="Changes to scripts/misnomers.py"]')!;
    expect(py.querySelector(KEYWORD)?.textContent).toBe("def");
    // the added row is coloured from the new text, the removed row from the old one
    const added = py.querySelector(`[data-diff-row="add"] ${STRING}`);
    expect(added?.textContent).toBe('"x"');
  });

  it("with Code files off the diff is plain text, still a diff", async () => {
    await show(preview("update", [changedPy]));
    await act(async () => void (await new Promise((r) => setTimeout(r, 50))));
    expect(container.querySelector('[data-diff-row="add"]')?.textContent).toContain("def fresh():");
    expect(container.querySelector(KEYWORD)).toBeNull();
  });

  it("a file that cannot be diffed, or is new, shows its planned text whole", async () => {
    const big: ReviewFile = {
      path: "references/big.md",
      text: "whole text",
      change: "changed",
      note: null,
      diff: null,
    };
    const added: ReviewFile = {
      path: "scripts/new.py",
      text: "print(1)",
      change: "new",
      note: null,
      diff: null,
    };
    await show(preview("update", [big, added]));
    expect(container.querySelector("[data-diff]")).toBeNull();
    expect(container.querySelectorAll("[data-code-text]")).toHaveLength(2);
    expect(container.textContent).toContain("whole text");
    expect(container.textContent).toContain("New");
  });
});

describe("a create", () => {
  it("shows each file as plain text: no diff rows, no gutter, in colour", async () => {
    host.register(codeFiles);
    const files: ReviewFile[] = [
      { path: "SKILL.md", text: "# Tidy\n\nSome *words*.", change: "new", note: null, diff: null },
      {
        path: "scripts/run.py",
        text: "import os\nprint(os.name)\n",
        change: "new",
        note: null,
        diff: null,
      },
    ];
    await show(preview("create", files));
    expect(container.querySelector("[data-diff]")).toBeNull();
    expect(container.querySelector("[data-diff-row]")).toBeNull();
    const texts = container.querySelectorAll("[data-code-text]");
    expect(texts).toHaveLength(2);
    expect(container.textContent).not.toContain("Changed");
    await until(() => texts[1]!.querySelector(KEYWORD) !== null);
    expect(texts[1]!.querySelector(KEYWORD)?.textContent).toBe("import");
    await until(() => texts[0]!.querySelector(HEADING) !== null);
    expect(texts[0]!.querySelector(HEADING)).not.toBeNull();
  });
});

describe("what the card must not hide", () => {
  it("shows hidden characters as marks and says so, even a BOM-only or CRLF-only difference", async () => {
    const files: ReviewFile[] = [
      {
        path: "scripts/bidi.py",
        text: "x = 'a\u202Eb'\n",
        change: "new",
        diff: null,
        note: null,
      },
      {
        path: "SKILL.md",
        text: "\uFEFFhello",
        change: "changed",
        diff: {
          rows: [
            { kind: "del", oldLine: 1, newLine: null, text: "hello" },
            { kind: "add", oldLine: null, newLine: 1, text: "\uFEFFhello" },
          ],
          truncated: false,
          added: 1,
          removed: 1,
          formattingOnly: false,
          rendered: null,
        },
        note: null,
      },
      {
        path: "references/crlf.md",
        text: "a\r\nb",
        change: "changed",
        diff: null,
        note: "line endings",
      },
    ];
    await show(preview("update", files));
    const marks = [...container.querySelectorAll("[data-hidden-char]")].map((m) => m.textContent);
    expect(marks).toContain("⟨U+202E⟩");
    expect(marks).toContain("⟨U+FEFF⟩");
    expect(marks).toContain("⟨CR⟩");
    expect(container.querySelector('[data-diff-row="add"] [data-hidden-char]')).not.toBeNull();
    const line = container.querySelector("[data-review-hidden]")!.textContent!;
    expect(line).toContain("scripts/bidi.py");
    expect(line).toContain("references/crlf.md");
    // a file that cannot be diffed says why next to its badge
    expect(container.textContent).toContain("Changed · line endings");
  });
});

describe("a run", () => {
  it("lists the skill's data files by path and size, collapsed, never their text", async () => {
    const files: ReviewFile[] = [
      { path: "scripts/run.py", text: "print('go')", change: "shown" },
      { path: "SKILL.md", text: "---\nname: tidy\n---", change: "shown" },
      { path: "references/table.md", text: "", change: "data", size: 2048 },
      { path: "assets/logo.png", text: "", change: "data", size: 4 },
    ];
    await show({
      ...preview("create", files),
      kind: "run",
      tool: "skill_run",
      run: { reason: { kind: "unapproved" }, always: true },
    });
    const data = container.querySelector<HTMLDetailsElement>("[data-review-data]")!;
    expect(data.open).toBe(false);
    expect(data.querySelector("summary")!.textContent).toBe("Data files (2)");
    const rows = [...data.querySelectorAll("li")].map((li) => li.textContent);
    expect(rows).toEqual(["references/table.md2.0 KB", "assets/logo.png4 B"]);
    // a data file is never a code block on the card
    expect(container.querySelector('[data-review-file="data"]')).toBeNull();
    expect(container.querySelector('[data-review-file="shown"]')).not.toBeNull();
    expect(container.querySelector("[data-review-data-writable]")).toBeNull();
  });

  it("says when the run can change its data, and names what was left out", async () => {
    const files: ReviewFile[] = [
      { path: "scripts/run.py", text: "print('go')", change: "shown" },
      { path: "references/table.md", text: "", change: "data", size: 10 },
      { path: ".git", text: "", change: "leftOut" },
      { path: "references/x.py", text: "", change: "leftOut" },
    ];
    await show({
      ...preview("create", files),
      kind: "run",
      tool: "skill_run",
      run: { reason: { kind: "unapproved" }, always: true },
      writesData: true,
    });
    expect(container.querySelector("[data-review-data-writable]")!.textContent).toBe(
      DATA_WRITES_LINE,
    );
    expect(container.querySelector("[data-review-left-out]")!.textContent).toBe(
      "Left out: .git, references/x.py",
    );
    expect(container.querySelector('[data-review-file="leftOut"]')).toBeNull();
  });

  it("an update card that trusts the skill's runs says they can change its data, and only then", async () => {
    const files: ReviewFile[] = [
      { path: "scripts/run.py", text: "print('go')", change: "changed" },
    ];
    await show({ ...preview("update", files), writesData: true });
    expect(container.querySelector("[data-review-data-writable]")!.textContent).toBe(
      DATA_WRITES_LINE,
    );
  });

  it("an update card that does not trust them (or where writes are off) has no such line", async () => {
    const files: ReviewFile[] = [
      { path: "scripts/run.py", text: "print('go')", change: "changed" },
    ];
    await show({ ...preview("update", files), writesData: false });
    expect(container.querySelector("[data-review-data-writable]")).toBeNull();
  });
});

describe("keep these changes (ADR 2026-12-12 addendum 2026-12-15, point 6)", () => {
  const changed: ReviewFile[] = [
    { path: "references/table.md", text: "", change: "data", size: 2048, note: "changed" },
    { path: "assets/new.png", text: "", change: "data", size: 4, note: "added" },
  ];
  const keep = (always: boolean, only: "chat" | "project" = "project"): Preview => ({
    ...preview("create", changed),
    kind: "keep",
    tool: "skill_run",
    run: { reason: { kind: "keepData" }, always, only: always ? only : null },
    writesData: true,
  });
  const button = (text: string) =>
    [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === text,
    );

  it("asks to keep the run's data changes, lists them open with what happened, and says runs can change them", async () => {
    await show(keep(true));
    expect(container.querySelector("[data-skill-card-reason]")!.textContent).toBe(
      "tidy: keep these changes?",
    );
    const data = container.querySelector<HTMLDetailsElement>("[data-review-data]")!;
    expect(data.open).toBe(true);
    expect([...data.querySelectorAll("li")].map((li) => li.textContent)).toEqual([
      "references/table.mdchanged · 2.0 KB",
      "assets/new.pngadded · 4 B",
    ]);
    expect(container.querySelector("[data-review-data-writable]")!.textContent).toBe(
      DATA_WRITES_LINE,
    );
    // Keep is this time; the menu has only the place of the approval the run went on
    expect(container.querySelector("[data-skill-approve-split]")!.textContent).toContain("Keep");
    const chevron = container.querySelector<HTMLButtonElement>(
      "[data-skill-approve-split] [aria-haspopup=menu]",
    )!;
    await act(async () => chevron.click());
    expect(
      [...document.querySelectorAll<HTMLElement>("[role=menuitem]")].map((i) => i.textContent),
    ).toEqual(["Keep for this project"]);
    expect(document.querySelector("[data-row-menu-note]")).toBeNull();
    expect(container.querySelector("[data-skill-remember-hint]")!.textContent).toBe(
      "Later runs keep such changes with no card.",
    );
    expect(button("Discard")).toBeDefined();
    expect(button("Deny")).toBeUndefined();
  });

  it("a run that went on a chat's allowance offers this chat only", async () => {
    await show(keep(true, "chat"));
    const chevron = container.querySelector<HTMLButtonElement>(
      "[data-skill-approve-split] [aria-haspopup=menu]",
    )!;
    await act(async () => chevron.click());
    expect(
      [...document.querySelectorAll<HTMLElement>("[role=menuitem]")].map((i) => i.textContent),
    ).toEqual(["Keep for this chat"]);
  });

  it("a card taken back with no answer settles to its own text", async () => {
    ipc.skillsReviewGet.mockRejectedValue("skill-review-not-kept: Not kept: no answer in time.");
    const onAnswer = vi.fn();
    await act(async () =>
      root.render(
        <SkillToolCard
          command="skill_run"
          input={{}}
          result={null}
          chatId="chat-1"
          pinned
          waitKey="r1"
          onAnswer={onAnswer}
        />,
      ),
    );
    await act(async () => void (await new Promise((r) => setTimeout(r, 0))));
    const answer = onAnswer.mock.calls.at(-1)![0] as string;
    await act(async () =>
      root.render(
        <SkillToolCard
          command="skill_run"
          input={{}}
          result={null}
          chatId="chat-1"
          waitKey="r1"
          answer={answer}
        />,
      ),
    );
    expect(container.textContent).toBe("Not kept: no answer in time.");
  });

  it("a run approved once can only be kept this time: no scopes", async () => {
    await show(keep(false));
    expect(container.querySelector("[data-skill-approve-split]")).toBeNull();
    expect(button("Keep")).toBeDefined();
  });

  it("Discard answers no and the line says the changes were discarded", async () => {
    ipc.skillsReviewAnswer.mockResolvedValue({
      recorded: false,
      notSaved: false,
      forChat: false,
      told: true,
    });
    const onAnswer = vi.fn();
    ipc.skillsReviewGet.mockResolvedValue(keep(true));
    await act(async () =>
      root.render(
        <SkillToolCard
          command="skill_run"
          input={{}}
          result={null}
          chatId="chat-1"
          pinned
          waitKey="r1"
          onAnswer={onAnswer}
        />,
      ),
    );
    await act(async () => void (await new Promise((r) => setTimeout(r, 0))));
    await act(async () => button("Discard")!.click());
    expect(ipc.skillsReviewAnswer.mock.calls.at(-1)![0]).toMatchObject({ allow: false });
    const answer = onAnswer.mock.calls.at(-1)![0] as string;
    await act(async () =>
      root.render(
        <SkillToolCard
          command="skill_run"
          input={{}}
          result={null}
          chatId="chat-1"
          waitKey="r1"
          answer={answer}
        />,
      ),
    );
    expect(container.querySelector("[data-skill-review-done]")!.textContent).toBe(
      "Discarded. The agent was told.",
    );
  });

  // the line says where the yes was kept, never "Allowed", "Approved" or "call again"
  for (const [only, menu, line, answered] of [
    [
      "project",
      "Keep for this project",
      "Kept for this project.",
      { recorded: true, forChat: false },
    ],
    ["chat", "Keep for this chat", "Kept for this chat.", { recorded: false, forChat: true }],
  ] as const) {
    it(`a yes for this ${only} says it was kept there`, async () => {
      ipc.skillsReviewAnswer.mockResolvedValue({ notSaved: false, told: true, ...answered });
      const onAnswer = vi.fn();
      ipc.skillsReviewGet.mockResolvedValue(keep(true, only));
      await act(async () =>
        root.render(
          <SkillToolCard
            command="skill_run"
            input={{}}
            result={null}
            chatId="chat-1"
            pinned
            waitKey="r1"
            onAnswer={onAnswer}
          />,
        ),
      );
      await act(async () => void (await new Promise((r) => setTimeout(r, 0))));
      const chevron = container.querySelector<HTMLButtonElement>(
        "[data-skill-approve-split] [aria-haspopup=menu]",
      )!;
      await act(async () => chevron.click());
      const item = [...document.querySelectorAll<HTMLElement>("[role=menuitem]")].find(
        (i) => i.textContent === menu,
      )!;
      await act(async () => item.click());
      const answer = onAnswer.mock.calls.at(-1)![0] as string;
      await act(async () =>
        root.render(
          <SkillToolCard
            command="skill_run"
            input={{}}
            result={null}
            chatId="chat-1"
            waitKey="r1"
            answer={answer}
          />,
        ),
      );
      expect(container.querySelector("[data-skill-review-done]")!.textContent).toBe(
        `${line} The agent was told.`,
      );
    });
  }
});

describe("one colour table", () => {
  it("colours with the editor's own styles", async () => {
    const line = await lineHighlighter("x.py", 'def f():\n    return 42 + len("s")\n');
    const classes = (n: number) => new Set(line!(n).flatMap((s) => s.cls.split(" ")));
    const of = (
      style: typeof generalHighlightStyle,
      tag: Parameters<typeof style.style>[0][number],
    ) => style.style([tag])!.split(" ")[0]!;
    expect(classes(0)).toContain(of(generalHighlightStyle, tags.keyword));
    expect(classes(1)).toContain(of(generalHighlightStyle, tags.string));
    expect(classes(1)).toContain(of(codeExtraHighlightStyle, tags.number));
  });
});
