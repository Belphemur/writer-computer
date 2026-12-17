// ADR 2026-12-16 "Show Writer's own tool calls as readable rows": a call of one of Writer's
// commands, as Claude's MCP tool, OpenCode's plugin tool or a bare `writer <command>` in the shell
// (Rust tags it), renders as one Writer row from the registry's generated table: its words and
// title values, its arguments as fields, its result (a run's sections) and a Raw toggle.
// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";
import claude from "@shared/agent-tools/claude.json";
import vectors from "@shared/run-report-vectors.json";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { ToolRow } from "@features/agent/web/components/tool-row";
import { groupTitle, mcpPrefix } from "@features/agent/web/lib/tool-kinds";
import { parseRunReport } from "@features/agent/web/lib/run-report";
import {
  rowLabel,
  shownResult,
  writerCallOf,
  writerTitle,
} from "@features/agent/web/lib/writer-call";
import { agentToolCardContributions } from "@/lib/features/agent-tool-cards";
import { subagentActivity, subagentCounts } from "@features/agent/web/lib/subagents";
import type { ToolBlock } from "@features/agent/web/lib/transcript";
import type { AgentEvent, WriterShellCall } from "@features/agent/web/lib/events";
import {
  emptyMeta,
  foldAssistantEvents,
  parseChatNote,
  serializeChatNote,
  type ChatNoteDoc,
} from "@features/agent/web/lib/chat-note";
import { chatFromNote } from "@features/agent/web/lib/chat-from-note";
import opencodeTools from "../../opencode/tools.json";
import { registerFixtureBackend } from "./helpers/fixture-backend";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const CLAUDE = mcpPrefix(claude.mcp, "writer");
const OPENCODE = mcpPrefix(opencodeTools.mcp, "writer");

let removeBackend: (() => void) | undefined;
beforeEach(() => {
  removeBackend = registerFixtureBackend({ toolTable: opencodeTools });
});
afterEach(() => removeBackend?.());

function tool(partial: Partial<ToolBlock> & Pick<ToolBlock, "tool">): ToolBlock {
  return {
    kind: "tool",
    id: "t1",
    messageId: "m1",
    parentToolCallId: null,
    inputText: "",
    input: {},
    hasInput: true,
    status: "ok",
    output: null,
    truncated: false,
    permission: null,
    ...partial,
  };
}

const RUN_INPUT = { skill: "jira-api", script: "scripts/jira.py", args: '["--board","OPS"]' };
const RUN_OUTPUT = "exit 0 (0.9 s)\n--- stdout ---\n3 issues\n";

function render(block: ToolBlock, open = true) {
  const host = document.createElement("div");
  act(() =>
    createRoot(host).render(
      <ChatIdContext.Provider value="chat-1">
        <ToolRow block={block} />
      </ChatIdContext.Provider>,
    ),
  );
  if (open) act(() => host.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click());
  return host;
}

const title = (host: HTMLElement) =>
  host.querySelector("button[aria-expanded] span[title]")!.textContent;

const fields = (host: HTMLElement) =>
  [...host.querySelectorAll("[data-writer-arg]")].map((f) => [
    f.getAttribute("data-writer-arg"),
    f.querySelector("dd")!.textContent,
  ]);

describe("the Writer row", () => {
  it("reads the same for Claude's spelling of the tool and OpenCode's", () => {
    const rows = [CLAUDE, OPENCODE].map((prefix) =>
      render(tool({ tool: `${prefix}skill_run`, input: RUN_INPUT, output: RUN_OUTPUT })),
    );
    for (const host of rows) {
      expect(title(host)).toBe("Ran skill jira-api · scripts/jira.py");
      expect(host.textContent).not.toContain("mcp__writer__");
    }
    expect(fields(rows[0]!)).toEqual(fields(rows[1]!));
  });

  it("shows a JSON list given as text as its items, not as escaped text", () => {
    const host = render(tool({ tool: `${CLAUDE}skill_run`, input: RUN_INPUT, output: RUN_OUTPUT }));
    const items = [...host.querySelectorAll('[data-writer-arg="args"] li')].map(
      (li) => li.textContent,
    );
    expect(items).toEqual(["--board", "OPS"]);
    expect(host.querySelector('[data-writer-arg="args"]')!.textContent).not.toContain("\\");
  });

  it("is the same row for a shell call Rust read as the command", () => {
    const writerCommand: WriterShellCall = {
      command: "skill_run",
      input: RUN_INPUT,
      streamed: [],
    };
    const shell = render(
      tool({
        tool: "Bash",
        input: {
          command:
            'writer skill_run skill=jira-api script=scripts/jira.py args=\'["--board","OPS"]\'',
        },
        writerCommand,
        output: RUN_OUTPUT,
      }),
    );
    const direct = render(
      tool({ tool: `${CLAUDE}skill_run`, input: RUN_INPUT, output: RUN_OUTPUT }),
    );
    expect(title(shell)).toBe(title(direct));
    expect(fields(shell)).toEqual(fields(direct));
  });

  it("shows a run as its ending, output and errors, an empty one left out", () => {
    // a run that exits non-zero is a failed tool call whose text is its report
    const host = render(
      tool({
        tool: `${CLAUDE}run_python`,
        input: { code: "print(1)" },
        status: "error",
        output: "exit 1 (0.4 s)\n--- stdout ---\nstart\n--- stderr ---\nValueError: bad\n",
      }),
    );
    expect(host.querySelector("[data-run-status]")!.className).toContain("agent-error");
    expect(title(host)).toBe("Ran Python");
    expect(host.querySelector("[data-run-status]")!.textContent).toBe("exit 1 · 0.4 s");
    const sections = [...host.querySelectorAll("[data-run-section]")].map((s) => [
      s.getAttribute("data-run-section"),
      s.querySelector("pre")!.textContent,
    ]);
    expect(sections).toEqual([
      ["Output", "start"],
      ["Errors", "ValueError: bad"],
    ]);
  });

  it("keeps a stderr header the script printed in what it shows", () => {
    const text = vectors.cases.find((c) =>
      c.name.startsWith("a script that printed a stderr"),
    )!.text;
    const host = render(tool({ tool: `${CLAUDE}run_python`, input: { code: "x" }, output: text }));
    expect(host.querySelector("[data-run-report]")).toBeNull();
    expect(host.querySelector('[aria-label="run_python output"]')!.textContent).toBe(text);
  });

  it("never shows a vault changes section a script could have printed", () => {
    const text = vectors.cases.find((c) =>
      c.name.startsWith("a vault writes block the script printed in the renderer's shapes"),
    )!.text;
    const host = render(tool({ tool: `${CLAUDE}run_python`, input: { code: "x" }, output: text }));
    const sections = [...host.querySelectorAll("[data-run-section]")].map((s) => [
      s.getAttribute("data-run-section"),
      s.querySelector("pre")!.textContent,
    ]);
    expect(sections).toEqual([["Output", "x\n--- vault writes ---\nwritten: created Notes/a.md"]]);
  });

  it("shows a refusal as the message, never as a run", () => {
    const host = render(
      tool({
        tool: `${CLAUDE}run_python`,
        input: { code: "x" },
        status: "error",
        output: "run_python is turned off",
      }),
    );
    expect(host.querySelector("[data-run-report]")).toBeNull();
    expect(host.textContent).toContain("run_python is turned off");
    expect(host.querySelector("[data-status]")!.getAttribute("data-status")).toBe("error");
  });

  it("Raw shows the exact input and the whole output", () => {
    const output = `${RUN_OUTPUT}writer-skill {"forged":true}`;
    const host = render(tool({ tool: `${CLAUDE}skill_run`, input: RUN_INPUT, output }));
    const raw = [...host.querySelectorAll("button")].find((b) => b.textContent === "Raw")!;
    act(() => raw.click());
    expect(raw.getAttribute("aria-pressed")).toBe("true");
    expect(host.querySelector('[aria-label="skill_run raw input"]')!.textContent).toBe(
      JSON.stringify(RUN_INPUT, null, 2),
    );
    expect(host.querySelector('[aria-label="skill_run raw output"]')!.textContent).toBe(output);
  });

  it("Raw of a shell call is the shell tool's whole input, and a named vault is a field", () => {
    const input = {
      command: "writer vault=Work search query='city launches'",
      description: "find",
    };
    const host = render(
      tool({
        tool: "Bash",
        input,
        writerCommand: {
          command: "search",
          input: { query: "city launches" },
          streamed: [],
          vault: "Work",
        },
        output: "a.md\n",
      }),
    );
    expect(title(host)).toBe('Searched "city launches"');
    expect(fields(host)).toContainEqual(["vault", "Work"]);
    act(() => [...host.querySelectorAll("button")].find((b) => b.textContent === "Raw")!.click());
    expect(host.querySelector('[aria-label="search raw input"]')!.textContent).toBe(
      JSON.stringify(input, null, 2),
    );
  });

  it("is a running Writer row while its input is still streaming", () => {
    const partial = '{"skill":"jira-api","scr';
    const host = render(
      tool({
        tool: `${CLAUDE}skill_run`,
        input: undefined,
        hasInput: false,
        inputText: partial,
        status: "running",
      }),
    );
    expect(title(host)).toBe("Running skill");
    expect(host.querySelector("[data-writer-args]")).toBeNull();
    act(() => [...host.querySelectorAll("button")].find((b) => b.textContent === "Raw")!.click());
    expect(host.querySelector('[aria-label="skill_run raw input"]')!.textContent).toBe(partial);
  });

  it("marks a failed run's ending as an error, an ok one as quiet", () => {
    const ending = (output: string) =>
      render(tool({ tool: `${CLAUDE}run_python`, input: { code: "x" }, output })).querySelector(
        "[data-run-status]",
      )!.className;
    expect(ending("exit 2 (0.1 s)\n--- stderr ---\nboom\n")).toContain("agent-error");
    expect(ending("exit 0 (0.1 s)\n--- stdout ---\nfine\n")).not.toContain("agent-error");
  });

  it("a call that only previews never reads as done", () => {
    const move = (input: Record<string, unknown>) =>
      title(render(tool({ tool: `${CLAUDE}move`, input })));
    expect(move({ path: "a.md", to: "B" })).toBe("Moved a.md · B");
    expect(move({ path: "a.md", to: "B", "dry-run": true })).toBe("Checked move of a.md · B");
    const draw = title(
      render(
        tool({ tool: `${CLAUDE}excalidraw_add`, input: { path: "D.excalidraw", check: true } }),
      ),
    );
    expect(draw).toBe("Checked drawing D.excalidraw");
  });

  it("a task's title names its target, a ref or the task itself", () => {
    expect(title(render(tool({ tool: `${CLAUDE}task_add`, input: { text: "Draft" } })))).toBe(
      "Added task Draft",
    );
    expect(title(render(tool({ tool: `${CLAUDE}task_done`, input: { ref: "Tasks.md:3" } })))).toBe(
      "Completed task in Tasks.md:3",
    );
  });

  it("never shows a hidden parameter", () => {
    const host = render(
      tool({
        tool: "Bash",
        input: { command: "writer tool name=skill_run session=ses_1 call=c1 arguments=-" },
        writerCommand: {
          command: "tool",
          input: { name: "skill_run", session: "ses_1", call: "c1", arguments: "{}" },
          streamed: ["arguments"],
        },
        output: "",
      }),
    );
    const names = fields(host).map(([n]) => n);
    expect(names).toContain("name");
    expect(names).not.toContain("session");
    expect(names).not.toContain("call");
    expect(host.textContent).not.toContain("ses_1");
  });

  it("leaves a tool of Writer's prefix the registry does not serve to the generic row", () => {
    const block = tool({ tool: `${CLAUDE}no_such_command`, input: { x: 1 }, output: "?" });
    expect(writerCallOf(block)).toBeUndefined();
    const host = render(block);
    expect(host.querySelector("[data-writer-call]")).toBeNull();
    expect(title(host)).toContain("no_such_command");
  });

  it("says what a write command did with its title values", () => {
    const call = writerCallOf(
      tool({
        tool: `${CLAUDE}property_set`,
        input: { name: "status", value: "done", path: "Projects/Plan.md" },
      }),
    )!;
    expect(call.spec.name).toBe("property:set");
    expect(writerTitle(call, false)).toBe("Set status · Projects/Plan.md");
    expect(writerTitle(call, true)).toBe("Setting status · Projects/Plan.md");
  });

  it("counts Writer calls in a group with the registry's nouns", () => {
    const runs = [1, 2, 3].map((i) => tool({ id: `r${i}`, tool: `${CLAUDE}skill_run` }));
    const searches = [1, 2].map((i) => tool({ id: `s${i}`, tool: `${OPENCODE}search` }));
    expect(groupTitle([...runs, ...searches], false)).toBe("3 skill runs, 2 searches");
    // a shell call counts as its command
    const viaShell = tool({
      tool: "Bash",
      writerCommand: { command: "search", input: { query: "x" }, streamed: [] },
    });
    expect(groupTitle([viaShell], false)).toBe("1 search");
    // a group with no Writer call reads as before
    expect(groupTitle([tool({ tool: "Bash" }), tool({ tool: "Bash" })], false)).toBe(
      "Ran 2 commands",
    );
  });
});

describe("where a Writer call's label and markers apply", () => {
  afterEach(() => agentToolCardContributions.remove("test.marker"));

  it("a sub-agent's latest activity reads like the row", () => {
    const last = tool({ tool: `${CLAUDE}skill_list`, status: "running" });
    expect(rowLabel(last, true)).toBe("Listing skills");
    const run = { children: [last] } as unknown as Parameters<typeof subagentActivity>[0];
    expect(subagentActivity(run)).toBe("Listing skills");
  });

  it("counts a sub-agent's reads and edits the same by tool and by shell", () => {
    const shellOf = (command: string, input: Record<string, string>, id: string) =>
      tool({
        id,
        tool: "Bash",
        input: { command: `writer ${command}` },
        writerCommand: { command, input, streamed: [] },
      });
    const byTool = [
      tool({ id: "a", tool: `${CLAUDE}read`, input: { path: "a.md" } }),
      tool({ id: "b", tool: `${OPENCODE}delete`, input: { path: "b.md" } }),
    ];
    const byShell = [
      shellOf("read", { path: "a.md" }, "a"),
      shellOf("delete", { path: "b.md" }, "b"),
    ];
    expect(subagentCounts(byShell)).toEqual(subagentCounts(byTool));
    expect(subagentCounts(byTool)).toEqual({ toolCalls: 2, filesRead: 1, edits: 1 });
    // the same file by both routes is one file read
    expect(subagentCounts([byTool[0]!, byShell[0]!]).filesRead).toBe(1);
  });

  it("takes a marker out only of the commands that can carry it", () => {
    agentToolCardContributions.add("test.marker", {
      id: "test.marker",
      owner: "test",
      commands: ["skill_run"],
      resultCommands: ["run_python"],
      Card: () => null,
      resultMarker: {
        lineOf: (lines) => lines.findLastIndex((l) => l.startsWith("marker ")),
        facts: () => [{ label: "Place", value: "vault" }],
      },
    });
    const text = "note text\nmarker {}";
    // a note that holds such a line is the note's text
    expect(shownResult(text, "read")).toEqual({ text, facts: [] });
    expect(shownResult(text, "skill_run").text).toBe("note text");
    // a script's output may print any line: a command a card only names in `resultCommands`
    // shows its whole output and no footer, so no script can forge the facts
    expect(shownResult(text, "run_python")).toEqual({ text, facts: [] });
  });
});

describe("the run report reader", () => {
  it("reads every shared vector as the Rust renderer wrote it", () => {
    for (const c of vectors.cases) expect(parseRunReport(c.text), c.name).toEqual(c.parsed);
  });
});

describe("a reopened chat", () => {
  const T0 = Date.UTC(2026, 11, 16, 9, 0, 0);
  const events = (id: string, toolName: string, input: unknown, writerCommand?: WriterShellCall) =>
    [
      {
        type: "tool-call-started",
        toolCallId: id,
        messageId: "m",
        tool: toolName,
        parentToolCallId: null,
      },
      {
        type: "tool-call-input",
        toolCallId: id,
        input,
        ...(writerCommand ? { writerCommand } : {}),
      },
      {
        type: "tool-call-finished",
        toolCallId: id,
        output: RUN_OUTPUT,
        isError: false,
        outcome: "ok",
        truncated: false,
      },
    ] as AgentEvent[];

  it("shows the same Writer rows, for each backend's spelling and for the shell route", () => {
    const shell: WriterShellCall = { command: "skill_run", input: RUN_INPUT, streamed: [] };
    const fold = foldAssistantEvents([
      ...events("t1", `${CLAUDE}skill_run`, RUN_INPUT),
      ...events("t2", `${OPENCODE}skill_run`, RUN_INPUT),
      ...events(
        "t3",
        "Bash",
        { command: "writer skill_run skill=jira-api script=scripts/jira.py" },
        shell,
      ),
    ]);
    const doc: ChatNoteDoc = {
      meta: { ...emptyMeta("5328964b-5fe4-4e06-8843-5cf92bdc9e7c", T0), title: "t" },
      messages: [
        { id: "u", role: "user", at: T0, text: "go" },
        {
          id: "a",
          role: "assistant",
          at: T0 + 1,
          text: "",
          tools: fold.tools,
          reason: "completed",
        },
      ],
    } as ChatNoteDoc;
    const back = chatFromNote(parseChatNote(serializeChatNote(doc)), { projectPath: null });
    const blocks = back.turns
      .flatMap((t) => t.blocks)
      .filter((b): b is ToolBlock => b.kind === "tool");
    const titles = blocks.map((b) => {
      const call = writerCallOf(b);
      return call && writerTitle(call, false);
    });
    expect(titles).toEqual(Array(3).fill("Ran skill jira-api · scripts/jira.py"));
    // the rows open to the same fields; the output is never kept in the note
    const opened = blocks.map((b) => fields(render(b)));
    expect(opened[1]).toEqual(opened[0]);
    expect(opened[2]).toEqual(opened[0]);
  });

  it("reopens a long call with its fields, each long value cut with a mark", () => {
    const code = `print(1)\n${"x".repeat(2000)}`;
    const long: WriterShellCall = {
      command: "run_python",
      input: { code, timeout: "60" },
      streamed: ["code"],
      vault: "Work",
    };
    const fold = foldAssistantEvents([
      ...events("t1", "Bash", { command: "writer vault=Work run_python code=- <<'EOF'" }, long),
      ...events("t2", `${CLAUDE}run_python`, { code, timeout: "60" }),
    ]);
    const doc: ChatNoteDoc = {
      meta: { ...emptyMeta("5328964b-5fe4-4e06-8843-5cf92bdc9e7c", T0), title: "t" },
      messages: [
        { id: "u", role: "user", at: T0, text: "go" },
        {
          id: "a",
          role: "assistant",
          at: T0 + 1,
          text: "",
          tools: fold.tools,
          reason: "completed",
        },
      ],
    } as ChatNoteDoc;
    const back = chatFromNote(parseChatNote(serializeChatNote(doc)), { projectPath: null });
    const blocks = back.turns
      .flatMap((t) => t.blocks)
      .filter((b): b is ToolBlock => b.kind === "tool");
    for (const b of blocks) {
      const call = writerCallOf(b)!;
      expect(call.spec.name).toBe("run_python");
      const kept = call.args.code as string;
      expect(kept.startsWith("print(1)")).toBe(true);
      expect(kept.endsWith("…")).toBe(true);
      expect(kept.length).toBeLessThanOrEqual(200);
      expect(call.args.timeout).toBe("60");
    }
    expect(writerCallOf(blocks[0]!)!.vault).toBe("Work");
  });
});
