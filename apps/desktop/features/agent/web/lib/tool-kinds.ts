/**
 * One registry for how a tool is named, grouped and summarised (docs/consolidation.md): the
 * permission card's "Type" line, the timeline row label and the group header all read it. The
 * tools themselves are data, a backend's table (`shared/agent-tools/<backend>.json`, spec
 * `SPECs/opencode-backend-spec.md` A11) that the Rust side reads too: this file spells no tool name.
 */
import claudeTable from "@shared/agent-tools/claude.json";
import writerCommands from "@shared/agent-tools/writer-commands.json";
import secretRules from "@shared/secret-rules.json";
import { agentBackendContributions } from "@/lib/features/agent-backends";
import { roleLabelOf } from "./agent-roles";
import type { PermissionPersist, PermissionSuggestion } from "./events";
import type { PermissionView } from "./transcript";

/** The neutral kinds: `shared/agent-tools/kinds.json` is the list (the Rust `Kind` and its test read
 * it too); `TOOL_KIND_KEYS` below makes the compiler hold this union to it. */
export type ToolKind =
  | "execute"
  | "edit"
  | "read"
  | "search"
  | "fetch"
  | "agent"
  | "advise"
  | "other";

/** Every `ToolKind` once: a kind added to the union and not here (or the reverse) fails to compile,
 * and the table test compares the keys with the shared list. */
export const TOOL_KIND_KEYS: Record<ToolKind, true> = {
  execute: true,
  edit: true,
  read: true,
  search: true,
  fetch: true,
  agent: true,
  advise: true,
  other: true,
};

/** What shared code asks of a tool beyond its kind (the Rust `Role`). */
export type ToolRole =
  | "read"
  | "shell"
  | "replace"
  | "multi-replace"
  | "create"
  | "launch"
  | "handback"
  | "resume"
  | "codemode"
  | "question"
  | "skill"
  | "todo";

type ToolSpec = {
  kind: ToolKind;
  /** Past and present verb for the row label ("Ran" / "Running"). */
  past: string;
  present: string;
  /** Input keys tried, in order, for the one-line primary argument. */
  primary: string[];
  /** Noun used by group headers ("Read 3 notes"). */
  noun: [singular: string, plural: string];
  /** The call opens one file (counted as a file read on a sub-agent card; a search is not). */
  readsFile?: boolean;
  /** What the opened row says when the call returned no text ("Advice not shown"). */
  emptyOutput?: string;
  role?: ToolRole;
  /** What the permission card says the agent wants to do, when "use <tool>" does not say it. */
  ask?: string;
  /** The input keys of an edit (`old`, `new`, `content`) and of a web request's `method`, when the
   *  table names them. */
  args?: { old?: string; new?: string; content?: string; method?: string };
};

/** A row of a table: the fields a row may leave to the table's `fallback`. */
type TableRow = {
  name?: string;
  kind: ToolKind;
  role?: ToolRole;
  past?: string;
  present?: string;
  noun?: [string, string];
  readsFile?: boolean;
  emptyOutput?: string;
  ask?: string;
  args?: { primary?: string[]; old?: string; new?: string; content?: string; method?: string };
};

type ToolTable = {
  fallback: TableRow;
  tools: TableRow[];
  mcp?: { serverPrefix: string };
};

/** The prefix of a server's tools in a table (`mcp__{server}__` for `writer` is `mcp__writer__`). */
export const mcpPrefix = (mcp: { serverPrefix: string }, server: string): string =>
  mcp.serverPrefix.replace("{server}", server);

/** A row completed with the fallback's words. */
function specOf(row: TableRow, fallback: TableRow): ToolSpec {
  return {
    kind: row.kind,
    past: row.past ?? fallback.past ?? "",
    present: row.present ?? fallback.present ?? "",
    primary: row.args?.primary ?? fallback.args?.primary ?? [],
    noun: row.noun ?? fallback.noun ?? ["tool", "tools"],
    ...(row.readsFile ? { readsFile: true } : {}),
    ...(row.emptyOutput ? { emptyOutput: row.emptyOutput } : {}),
    ...(row.role ? { role: row.role } : {}),
    ...(row.ask ? { ask: row.ask } : {}),
    ...(row.args ? { args: row.args } : {}),
  };
}

// ---------------------------------------------------------------------------------------------
// Writer's own commands: one table generated from the Rust command registry
// (`shared/agent-tools/writer-commands.json`, `src-tauri/src/cli/writer_commands.rs`), the same for
// every backend and route. Nothing here names a command.

/** How a parameter's value reads in a Writer row (the registry's `ParamSpec::show`). */
export type WriterShow =
  | "text"
  | "path"
  | "note"
  | "query"
  | "code"
  | "json"
  | "list"
  | "secret-name";

export type WriterParam = {
  name: string;
  show: WriterShow;
  /** For `code`: the extension the code view colours it as (`py`). */
  extension?: string;
  /** Plumbing (a session or call id): never shown. */
  hidden?: boolean;
  /** The file the command opens is the value with the first of these when it ends with none
   *  (`ParamSpec::suffixes`): what a link opens (`withSuffix`). */
  suffixes?: string[];
};

/** One command as the registry describes its call (`CommandSpec::row`). */
export type WriterCommandSpec = {
  /** The command's name (`property:set`). */
  name: string;
  /** Its tool name when it is served as a tool (`property_set`). */
  tool?: string;
  kind: ToolKind;
  past: string;
  present: string;
  noun: [singular: string, plural: string];
  /** The parameters whose values complete the title, in order. */
  title: string[];
  /** The result is a run's report (`run-report.ts`). */
  report?: boolean;
  readsFile?: boolean;
  /** How the generic permission card speaks of the tool (`RowFacts::card`). */
  card: ToolKind;
  /** With `flag` given the call writes nothing: the title's words then (`Row::previews`). */
  preview?: { flag: string; past: string; present: string };
  params: WriterParam[];
  flags: string[];
};

type WriterTable = {
  server: string;
  /** The note's tool-input budget (UTF-16 units). */
  toolInputChars: number;
  /** The field caps `capWriterArgs` tries in order (UTF-16 units). */
  writerFieldCaps: number[];
  /** The show kinds a Writer row turns into a link (a cut value would link elsewhere). */
  linkShows: WriterShow[];
  /** The accepted prefixes of Writer's MCP server across the backend tables. */
  mcpPrefixes: string[];
  /** The keys the permission card takes a Writer tool's argument from, by its card kind. */
  cardArgs: Partial<Record<ToolKind, string[]>>;
  commands: Record<string, Omit<WriterCommandSpec, "name">>;
};

const WRITER = writerCommands as unknown as WriterTable;

/** The note's tool-input budget, shared with the Rust fold (`writer-commands.json`). */
export const MAX_TOOL_INPUT_CHARS = WRITER.toolInputChars;
/** The field caps `capWriterArgs` tries in order, shared with the Rust fold. */
export const WRITER_FIELD_CAPS: readonly number[] = WRITER.writerFieldCaps;
/** The show kinds a Writer row turns into a link (shared with the Rust fold). */
export const LINK_SHOWS: ReadonlySet<WriterShow> = new Set(WRITER.linkShows);

const WRITER_SPECS = new Map<string, WriterCommandSpec>(
  Object.entries(WRITER.commands).map(([name, c]) => [name, { ...c, name }]),
);
const WRITER_BY_TOOL = new Map<string, WriterCommandSpec>(
  [...WRITER_SPECS.values()].flatMap((c) => (c.tool ? [[c.tool, c] as const] : [])),
);

/** A command of Writer's registry by its name, `undefined` for a name it does not have. */
export const writerCommandSpec = (command: string): WriterCommandSpec | undefined =>
  WRITER_SPECS.get(command);

/** A Writer command's words as a tool row's spec (label, group count, icon). */
const specOfCommand = (c: WriterCommandSpec): ToolSpec => ({
  kind: c.kind,
  past: c.past,
  present: c.present,
  primary: c.title,
  noun: c.noun,
  ...(c.readsFile ? { readsFile: true } : {}),
});

/** The tools of a table by name, and the prefix it gives Writer's own tools. */
export function buildSpecs(table: ToolTable) {
  const specs = new Map<string, ToolSpec>(
    table.tools.map((row) => [row.name ?? "", specOf(row, table.fallback)]),
  );
  const mcp = table.mcp && { prefix: mcpPrefix(table.mcp, WRITER.server) };
  return { specs, mcp, fallback: specOf(table.fallback, table.fallback), table };
}

type Specs = ReturnType<typeof buildSpecs>;

const TABLE = buildSpecs(claudeTable as unknown as ToolTable);

const contributed = new WeakMap<object, Specs>();

/** Claude's table first, then every registered backend's (tool names do not collide across
 *  backends, `agent-tool-table.test.ts`). Read at each call: a backend's feature may be turned on
 *  or off while the window is open. */
function tables(): Specs[] {
  return [
    TABLE,
    ...agentBackendContributions.list().map((b) => {
      const t = b.toolTable as object;
      let specs = contributed.get(t);
      if (!specs) contributed.set(t, (specs = buildSpecs(t as ToolTable)));
      return specs;
    }),
  ];
}

/** A tool by its name, or a call or request of it that may be marked as another server's
 *  (`foreign`, set by the app for a tool named like Writer's that Writer did not list to the
 *  chat's process, ADR 2026-12-15): such a call is never one of Writer's. A shell call the backend
 *  read as a Writer command carries it (`writerCommand`, `agent/shell_writer.rs`). */
export type ToolRef =
  | string
  | { tool: string; foreign?: boolean; writerCommand?: { command: string } };

const refOf = (ref: ToolRef): { tool: string; foreign: boolean } =>
  typeof ref === "string"
    ? { tool: ref, foreign: false }
    : { tool: ref.tool, foreign: !!ref.foreign };

/** The Writer command a tool of Writer's server is, from the shared accepted server prefixes
 *  (`writer-commands.json`, generated from every backend table) and the registry's tool names;
 *  `undefined` for any other tool, a name the registry does not serve, and a call marked as
 *  another server's. */
function writerToolSpec(ref: ToolRef): WriterCommandSpec | undefined {
  const { tool, foreign } = refOf(ref);
  if (foreign) return undefined;
  for (const prefix of WRITER.mcpPrefixes) {
    if (tool.startsWith(prefix)) {
      const hit = WRITER_BY_TOOL.get(tool.slice(prefix.length));
      if (hit) return hit;
    }
  }
  return undefined;
}

/** The command of Writer's own MCP server a tool call is (`skill_create` for Claude's
 *  `mcp__writer__skill_create` and OpenCode's `writer_skill_create`, `property:set` for
 *  `..._property_set`); `undefined` for any other tool. */
export const writerCommandOf = (ref: ToolRef): string | undefined => writerToolSpec(ref)?.name;

/** The Writer command a call is by either route: its tool name, or the shell command the backend
 *  read (`writerCommand`). */
export function writerSpecOf(ref: ToolRef): WriterCommandSpec | undefined {
  const viaShell = typeof ref === "string" ? undefined : ref.writerCommand?.command;
  return viaShell !== undefined ? writerCommandSpec(viaShell) : writerToolSpec(ref);
}

export const toolSpec = (ref: ToolRef): ToolSpec => {
  const { tool, foreign } = refOf(ref);
  for (const t of tables()) {
    const spec = t.specs.get(tool);
    if (spec) return spec;
  }
  const writer = foreign ? undefined : writerToolSpec(ref);
  return writer ? specOfCommand(writer) : TABLE.fallback;
};

/** What a row reads as: the Writer command a call is by either route, else its tool. The kind
 *  of its icon and the noun its group counts. */
export function rowSpec(ref: ToolRef): ToolSpec {
  const writer = writerSpecOf(ref);
  return writer ? specOfCommand(writer) : toolSpec(ref);
}
/** What a call is, the same by either route (a Writer command by its tool or by the shell). */
export const toolKind = (ref: ToolRef): ToolKind => rowSpec(ref).kind;
export const readsFile = (ref: ToolRef): boolean => rowSpec(ref).readsFile === true;
/** The role of a tool, when it has one (`shell`, `create`, `launch` ...). */
export const toolRole = (ref: ToolRef): ToolRole | undefined => toolSpec(ref).role;
/** A sub-agent's hand-back of its report (role `handback`). */
export const isHandback = (ref: ToolRef): boolean => toolRole(ref) === "handback";
/** The name of the first tool with `role` in the table (the one a rule is written for). */
export const toolNameOf = (role: ToolRole): string | undefined =>
  TABLE.table.tools.find((t) => t.role === role)?.name;

/** Every registered table, for the test that holds them to one meaning per tool name. */
export const toolTablesForTests = (): Specs[] => tables();

export const KIND_LABEL: Record<ToolKind, string> = {
  execute: "Run a command",
  edit: "Edit a file",
  read: "Read",
  search: "Search",
  fetch: "Fetch from the web",
  agent: "Run a subagent",
  advise: "Consult the advisor",
  other: "Other",
};

export function asRecord(input: unknown): Record<string, unknown> | null {
  if (typeof input === "object" && input !== null && !Array.isArray(input))
    return input as Record<string, unknown>;
  return null;
}

/** The first of `keys` holding text in `input`, on one line. */
function firstOf(keys: readonly string[], input: unknown): string {
  const rec = asRecord(input);
  if (!rec) return typeof input === "string" ? firstLine(input) : "";
  for (const key of keys) {
    const v = rec[key];
    if (typeof v === "string" && v) return firstLine(v);
  }
  return "";
}

/** The one-line argument shown next to the verb: the command, path, pattern or URL. A web request
 *  that is not a plain read says its method first ("POST https://…"). */
export function primaryArg(ref: ToolRef, input: unknown): string {
  const spec = toolSpec(ref);
  const arg = firstOf(spec.primary, input);
  const method = spec.args?.method ? firstOf([spec.args.method], input).toUpperCase() : "";
  return arg && method && method !== "GET" ? `${method} ${arg}` : arg;
}

export function firstLine(text: string): string {
  return text.split("\n", 1)[0]!.trim();
}

/** The code points of `text` when it has more than `max` of them, else `null` (a text no longer
 *  than `max` UTF-16 units is not counted). The one measure of every cut. */
export function overChars(text: string, max: number): string[] | null {
  if (text.length <= max) return null;
  const chars = Array.from(text);
  return chars.length > max ? chars : null;
}

/** `text` whole when it has at most `max` code points, else its first `keep` and "…" (by default
 *  `max - 1`, so the cut fits in `max`). By code points, so a cut never splits an emoji: the one
 *  cut of a label, a note's Writer argument and a sub-agent's report. */
export function truncate(text: string, max: number, keep = max - 1): string {
  const chars = overChars(text, max);
  return chars ? `${chars.slice(0, keep).join("")}…` : text;
}

/** Last path segment, for tidy labels; the full path stays in the expanded input. */
export function baseName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/** "Ran `ls`", "Reading notes.md": verb plus the primary argument. */
export function toolLabel(ref: ToolRef, input: unknown, running: boolean): string {
  const spec = toolSpec(ref);
  const tool = refOf(ref).tool;
  const verb = running ? spec.present : spec.past;
  // A codemode `execute` row is the script's header: its exact code and its inner calls are
  // the expanded body, never a truncated first line of code in the label.
  if (spec.role === "codemode") return verb;
  const arg = primaryArg(ref, input);
  const shown = spec.kind === "read" || spec.kind === "edit" ? baseName(arg) : arg;
  if (spec.kind === "other") return `${verb} ${tool}${shown ? `: ${truncate(shown, 80)}` : ""}`;
  return shown ? `${verb} ${truncate(shown, 80)}` : `${verb} ${tool}`;
}

/** "Ran 3 commands", "Read 2 notes", "Used 4 tools" for one run of consecutive tool calls; a run
 *  with Writer's own calls counts each noun the registry gives ("3 skill runs, 2 searches"), since
 *  a Writer command's words already name what it acted on ("Ran skill"). */
export function groupTitle(tools: readonly ToolRef[], running: boolean): string {
  if (tools.length === 0) return running ? "Working" : "Thought";
  const specs = tools.map(rowSpec);
  const kinds = new Set(specs.map((s) => s.noun[0]));
  const first = specs[0]!;
  if (tools.some((t) => writerSpecOf(t))) {
    const counts = new Map<string, { n: number; noun: [string, string] }>();
    for (const s of specs) {
      const c = counts.get(s.noun[0]) ?? { n: 0, noun: s.noun };
      c.n += 1;
      counts.set(s.noun[0], c);
    }
    return [...counts.values()]
      .map((c) => `${c.n} ${c.n === 1 ? c.noun[0] : c.noun[1]}`)
      .join(", ");
  }
  if (kinds.size === 1) {
    const [one, many] = first.noun;
    const n = tools.length;
    const verb = running ? first.present : first.past;
    return `${verb} ${n} ${n === 1 ? one : many}`;
  }
  return `${running ? "Using" : "Used"} ${tools.length} tools`;
}

// ---------------------------------------------------------------------------------------------
// Permission card

export type PermissionChoice = {
  persist: PermissionPersist;
  label: string;
  /** The rule text, when the choice adds one (the shell tool and its prefix: `<shell>(ls:*)`). */
  rule: string | null;
  /** The `ruleContent`s the answer keeps; absent keeps every rule offered. */
  rules?: string[];
};

function ruleText(s: PermissionSuggestion): string[] {
  return (s.rules ?? []).map((r) =>
    r.ruleContent ? `${r.toolName}(${r.ruleContent})` : r.toolName,
  );
}

const ruleContents = (s: PermissionSuggestion | undefined): string[] =>
  (s?.rules ?? []).flatMap((r) => (r.ruleContent ? [r.ruleContent] : []));

const isAllowRules = (s: PermissionSuggestion) => s.type === "addRules" && s.behavior !== "deny";

/** The rules "Always allow" saves: the CLI's suggestion or Writer's prefix proposal. */
const primaryRules = (suggestions: readonly PermissionSuggestion[]) =>
  suggestions.find((s) => isAllowRules(s) && s.proposal !== "exact");

/** Writer's "This exact command" proposal (Bash with no CLI rule). */
const exactRule = (suggestions: readonly PermissionSuggestion[]) =>
  suggestions.find((s) => isAllowRules(s) && s.proposal === "exact");

/**
 * The rules the user can untick before saving (spec 6.2): Writer's prefix proposal, or a CLI
 * suggestion carrying several rules. Empty when there is nothing to choose.
 */
export function ruleChips(suggestions: readonly PermissionSuggestion[]): string[] {
  const primary = primaryRules(suggestions);
  const rules = ruleContents(primary);
  return primary?.proposal === "prefix" || rules.length > 1 ? rules : [];
}

/** A shell rule Writer cannot keep for good (`secret_consumers::rules().shell_rule_max_chars`, the
 *  shared `secret-rules.json`): its project choice is not offered, so the press cannot fail on the
 *  store's limit. Only the shell tool's rules are kept by Writer; code points, as Rust counts. */
const tooLongToSave = (toolName: string | undefined, rules: readonly string[]) =>
  toolRole(toolName ?? toolNameOf("shell") ?? "") === "shell" &&
  rules.some((r) => [...r].length > secretRules.shellRuleMaxChars);

/**
 * "Always allow" choices, a pure function of the suggestions of the request (spec 6.2): the
 * CLI's, or Writer's Bash proposal when the CLI sent no rule (`bash_rules.rs`). `addRules`
 * offers project and chat scope for the ticked rules (all by default); a Writer proposal adds
 * "This exact command"; `setMode acceptEdits` offers auto-edit.
 */
export function permissionChoices(
  suggestions: readonly PermissionSuggestion[],
  ticked?: readonly string[],
): PermissionChoice[] {
  const out: PermissionChoice[] = [];
  const primary = primaryRules(suggestions);
  if (primary) {
    const chips = ruleChips(suggestions);
    const rules = chips.length > 0 ? [...(ticked ?? chips)] : undefined;
    const rule = rules
      ? rules
          .map((r) => `${primary.rules?.[0]?.toolName ?? toolNameOf("shell") ?? ""}(${r})`)
          .join(", ")
      : ruleText(primary).join(", ") || null;
    // what is saved is what is shown, never another suggestion of the request
    const shown = ruleText(primary);
    const saved = rules ?? (shown.length > 0 ? shown : undefined);
    if (!tooLongToSave(primary.rules?.[0]?.toolName, rules ?? ruleContents(primary)))
      out.push({ persist: "project", label: "In this project", rule, rules: saved });
    out.push({ persist: "session", label: "For this chat", rule, rules: saved });
  }
  const exact = exactRule(suggestions);
  if (exact && !tooLongToSave(exact.rules?.[0]?.toolName, ruleContents(exact))) {
    out.push({
      persist: "project",
      label: "This exact command",
      rule: ruleText(exact).join(", "),
      rules: ruleContents(exact),
    });
  }
  if (suggestions.some((s) => s.type === "setMode" && s.mode === "acceptEdits"))
    out.push({ persist: "accept-edits", label: "Auto-edit files this chat", rule: null });
  return out;
}

/** The request offers "Always allow" but not for good: its rule is over the limit, so only "Allow
 *  once" (and "For this chat" when offered) can follow. The card says so. */
export function alwaysTooLong(
  suggestions: readonly PermissionSuggestion[],
  ticked?: readonly string[],
): boolean {
  const primary = primaryRules(suggestions);
  const exact = exactRule(suggestions);
  if (!primary && !exact) return false;
  return !permissionChoices(suggestions, ticked).some((c) => c.persist === "project");
}

/** What Cmd+Shift+Enter answers: the first choice saved in the project. Undefined when the
 *  request offers no rule (an auto-edit-only request stays an "Allow once"). */
export function alwaysChoice(
  suggestions: readonly PermissionSuggestion[],
  ticked?: readonly string[],
): PermissionChoice | undefined {
  return permissionChoices(suggestions, ticked).find((c) => c.persist === "project");
}

/** "The agent wants to run Bash: ls" for the card body (spec 6.2). */
/** How the permission card speaks of a request: its kind (the summary's verb, the "Type:" line,
 *  whether it previews an edit) and its argument. A Writer tool by the registry's card facts
 *  (`card`, `cardArgs`), so it reads as before the registry described its rows (ADR 2026-12-16:
 *  cards unchanged); any other tool by its table. The one reading of both. */
export function permissionKind(req: PermissionView): { kind: ToolKind; arg: string } {
  const writer = writerToolSpec(req);
  if (!writer) return { kind: toolKind(req), arg: primaryArg(req, req.input) };
  const keys = WRITER.cardArgs[writer.card] ?? TABLE.fallback.primary;
  return { kind: writer.card, arg: firstOf(keys, req.input) };
}

export function permissionSummary(req: PermissionView): string {
  const name = req.displayName ?? req.tool;
  const { kind, arg } = permissionKind(req);
  // a sub-agent's request names its role ("Worker wants to edit ...")
  const who = req.by ? roleLabelOf(req.by) : "The agent";
  const { ask } = toolSpec(req);
  if (ask) return `${who} wants to ${ask}${arg ? `: ${truncate(arg, 140)}` : ""}`;
  switch (kind) {
    case "execute":
      return `${who} wants to run ${name}${arg ? `: ${truncate(arg, 140)}` : ""}`;
    case "edit": {
      const verb = toolRole(req) === "create" ? "write" : "edit";
      return `${who} wants to ${verb}${arg ? ` ${truncate(arg, 140)}` : ` with ${name}`}`;
    }
    default:
      return `${who} wants to use ${name}${arg ? `: ${truncate(arg, 140)}` : ""}`;
  }
}

/** Content preview for an edit in "Show details" (a replacement or a new file), capped at 200 lines. */
export function editPreview(tool: string, input: unknown): string | null {
  const rec = asRecord(input);
  if (!rec) return null;
  const cap = (s: string) => {
    const lines = s.split("\n");
    return lines.length > 200
      ? `${lines.slice(0, 200).join("\n")}\n… ${lines.length - 200} more lines`
      : s;
  };
  const keys = toolSpec(tool).args;
  const content = keys?.content && rec[keys.content];
  if (toolRole(tool) === "create" && typeof content === "string") return cap(content);
  const from = keys?.old && rec[keys.old];
  const to = keys?.new && rec[keys.new];
  if (typeof from === "string" && typeof to === "string")
    return cap(`- ${from.split("\n").join("\n- ")}\n+ ${to.split("\n").join("\n+ ")}`);
  return null;
}

/** The exact script of a codemode `execute` call (`input.code`), when the call's input is known. */
export function executeCode(input: unknown): string | null {
  const code = asRecord(input)?.code;
  return typeof code === "string" && code ? code : null;
}

/** A call with no arguments (`{}`, the advisor's): its row has no input to show. */
export const isEmptyInput = (input: unknown): boolean => {
  const rec = asRecord(input);
  return rec !== null && Object.keys(rec).length === 0;
};

/** Pretty JSON of a tool input for the expanded row (or the raw partial text while streaming). */
export function inputJson(input: unknown, partial: string): string {
  if (input === undefined) return partial;
  if (typeof input === "string") return input;
  try {
    return JSON.stringify(input, null, 2);
  } catch {
    return "(input cannot be shown)";
  }
}
