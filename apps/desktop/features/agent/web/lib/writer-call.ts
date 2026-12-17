// The one answer to "is this tool row a call of one of Writer's own commands, and with what?"
// (ADR 2026-12-16 "Show Writer's own tool calls as readable rows"). A call comes by one of two
// routes, treated alike: a tool of Writer's server (the backend's table spells it, `tool-kinds.ts`)
// with its input as the arguments, or a shell call the backend read as a bare `writer <command>`
// (`writerCommand`, set by Rust in `agent/shell_writer.rs`: the web never parses a command line).
// Everything the row shows comes from the registry's table (`writerCommandSpec`): no command is
// named here.

import { resultMarkers, type MarkerFact } from "@/lib/features/agent-tool-cards";
import type { ToolBlock } from "./transcript";
import { asRecord, toolLabel, truncate, writerSpecOf, type WriterCommandSpec } from "./tool-kinds";

export type WriterCall = {
  spec: WriterCommandSpec;
  /** The arguments by name: text, a flag as `true`, JSON values as the tool took them. */
  args: Record<string, unknown>;
  /** The tool's own route, or a `writer` command line in the shell. */
  via: "tool" | "shell";
  /** The vault a shell call named (`writer vault=<v> ...`): where the command ran. */
  vault?: string;
};

/** The Writer call a row is, `undefined` for any other tool (and for a name the registry does not
 *  serve: that row stays the generic one). */
export function writerCallOf(block: ToolBlock): WriterCall | undefined {
  const spec = writerSpecOf(block);
  if (!spec) return undefined;
  if (block.writerCommand) {
    // the shell's `key=value` words: a flag the command declares is given as `true`
    const args: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(block.writerCommand.input ?? {})) {
      args[k] = spec.flags.includes(k) && v === "true" ? true : v;
    }
    const vault = block.writerCommand.vault;
    // never empty: the CLI's parser refuses a bare `vault=` (`args::parse`), so no call is tagged
    return { spec, args, via: "shell", ...(typeof vault === "string" ? { vault } : {}) };
  }
  return { spec, args: asRecord(block.input) ?? {}, via: "tool" };
}

/** A value as the title shows it: text on one line, a query in quotes. */
function titleValue(call: WriterCall, name: string): string | null {
  const v = call.args[name];
  if (typeof v !== "string" || !v.trim()) return null;
  const line = truncate(v.split("\n", 1)[0]!.trim(), 80);
  const param = call.spec.params.find((p) => p.name === name);
  return param?.show === "query" ? `"${line}"` : line;
}

/** "Ran skill jira-api · scripts/jira.py", "Searched \"city launches\"": the command's words and
 *  the values of its title parameters that the call gave. */
export function writerTitle(call: WriterCall, running: boolean): string {
  // a call that only previews (`dry-run`, `check`) never reads as done
  const preview = call.spec.preview;
  const said = preview && call.args[preview.flag] === true ? preview : call.spec;
  const words = running ? said.present : said.past;
  const values = call.spec.title.flatMap((n) => titleValue(call, n) ?? []);
  return values.length > 0 ? `${words} ${values.join(" · ")}` : words;
}

/** A tool row's one-line label wherever it is shown (the row, a sub-agent's latest activity): a
 *  Writer call's title, else the tool's own label. */
export function rowLabel(block: ToolBlock, running: boolean): string {
  const call = writerCallOf(block);
  return call ? writerTitle(call, running) : toolLabel(block, block.input, running);
}

/** The arguments the row lists, in the command's order: every given, shown parameter. */
export function shownParams(call: WriterCall) {
  return call.spec.params.filter((p) => {
    if (p.hidden) return false;
    const v = call.args[p.name];
    return v !== undefined && v !== null && v !== "";
  });
}

/** The flags the call set. */
export const givenFlags = (call: WriterCall): string[] =>
  call.spec.flags.filter((f) => call.args[f] === true);

/** A result of `command` as the row shows it: without the marker lines of the features that are on
 *  and whose results it can carry (each by its own position rule), and their facts for the footer.
 *  Another command's output keeps a marker-looking line: it is the script's or the note's text. */
export function shownResult(text: string, command: string): { text: string; facts: MarkerFact[] } {
  const lines = text.split("\n");
  const facts: MarkerFact[] = [];
  for (const marker of resultMarkers(command)) {
    const at = marker.lineOf(lines);
    if (at < 0) continue;
    facts.push(...marker.facts(lines[at]!));
    lines.splice(at, 1);
  }
  return { text: lines.join("\n"), facts };
}

/** The file a parameter's value names (`registry::with_suffix`, its Rust twin): the value with the
 *  first of `suffixes` added when it ends with none of them, any case (`create path=New` made
 *  `New.md`). What a path or note field links; the field still shows the value as given. */
export function withSuffix(value: string, suffixes: readonly string[] = []): string {
  const lower = value.toLowerCase();
  const first = suffixes[0];
  return first === undefined || suffixes.some((s) => lower.endsWith(s)) ? value : value + first;
}
