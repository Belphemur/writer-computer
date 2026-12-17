/**
 * Sub-agent runs as the transcript shows them (spec `SPECs/native-agent-spec.md`, "Sub-agent
 * cards"): one card per `Agent`/`Task` launch call, holding the blocks that sub-agent made. Pure.
 *
 * What is known where: Rust says who the sub-agent is and which model it runs
 * (`subagent-started`, `SubagentMeta`), the CLI says how a run ended (`subagent-status`), the
 * stream says which blocks are the sub-agent's (`parentToolCallId`). This module only derives the
 * card's header (status, counts, elapsed time) from those; it never resolves a role or a model.
 *
 * One state per chat feeds every view: `Turn.subagents` (the metas) and the turns' blocks. The tray
 * above the composer (running and just-finished runs, [`trayRuns`]) and the transcript (a start
 * line and, once finished, a result card) both read it. Whether a run is done is Rust's decision
 * (`sub-agent` lifecycle, ADR 2026-11-18); nothing here infers it from a launch call's result.
 */
import { roleLabelOf, roleOf } from "./agent-roles";
import {
  isHandback,
  readsFile,
  toolKind,
  toolRole,
  primaryArg,
  asRecord,
  firstLine,
  truncate,
} from "./tool-kinds";
import type { Block, Chat, SubagentMeta, SubagentResume, ToolBlock, Turn } from "./transcript";
import { rowLabel, writerCallOf } from "./writer-call";

/** A launch call: the tool that starts a sub-agent (`Agent`, `Task`), or one that resumes an ended
 *  one (`SendMessage`, role `resume`), by the tools registry. */
export const isLaunchCall = (block: Block): block is ToolBlock =>
  block.kind === "tool" && toolKind(block) === "agent";

export type SubagentState = "running" | "done" | "failed" | "stopped" | "interrupted";

export type SubagentSegmentData = {
  /** The launch call id: what the card, the Changes card and the permission card key by. */
  id: string;
  launch: ToolBlock;
  meta: SubagentMeta | undefined;
  /** The blocks the sub-agent made, in stream order. */
  children: Block[];
};

/** Splits a turn's blocks into the main agent's blocks and one run per launch call. A block whose
 *  parent is not a launch call of this turn (a restored chat that kept no parents) stays with the
 *  main agent: the turn then reads flat, as before. */
export function splitRuns(turn: Pick<Turn, "blocks" | "subagents">): {
  main: Block[];
  runs: Map<string, SubagentSegmentData>;
} {
  const runs = new Map<string, SubagentSegmentData>();
  // a resume call is a run only once the backend started one for it (`subagents[id]`): a message to
  // a sub-agent that is still working, or an old note, leaves it a plain row
  for (const b of turn.blocks)
    if (isLaunchCall(b) && (toolRole(b) !== "resume" || turn.subagents?.[b.id]))
      runs.set(b.id, { id: b.id, launch: b, meta: turn.subagents?.[b.id], children: [] });
  const main: Block[] = [];
  for (const b of turn.blocks) {
    const parent = b.kind === "steer" ? null : (b.parentToolCallId ?? null);
    const run = parent === null ? undefined : runs.get(parent);
    if (run) run.children.push(b);
    else main.push(b);
  }
  return { main, runs };
}

/** The run's state: the backend's word (`subagent-status`). Without one yet, the launch call's own
 *  state while it runs; a launch that finished with no word at all (an old chat note that kept no
 *  state) never reported an end, so it is `interrupted`, not done. */
export function subagentState(run: SubagentSegmentData): SubagentState {
  const { launch, meta } = run;
  switch (meta?.status) {
    case "completed":
      return "done";
    case "failed":
    case "stopped":
    case "interrupted":
      return meta.status;
    case "running":
      return "running";
    default:
      break;
  }
  if (launch.status === "running" || launch.status === "waiting") return "running";
  if (launch.status === "error") return "failed";
  if (launch.status === "rejected" || launch.status === "interrupted") return "stopped";
  // the launch result came but the status word has not yet (same batch), or never will
  return meta ? "running" : "interrupted";
}

/** The model the run runs on: what its own messages reported, else the launch's tier. */
export const subagentModel = (run: SubagentSegmentData): string | null =>
  run.meta?.ranOn ?? run.meta?.model ?? null;

/** A tool of the run waits for the user's permission. */
export const subagentWaiting = (run: SubagentSegmentData): boolean =>
  run.children.some((b) => b.kind === "tool" && b.status === "waiting");

/** A block the rows list and the counts count: every block but a hand-back call that delivered
 *  while its own run (its part, [`listedParts`]) has a report to show in its place (`reported`:
 *  the card at the top of the block, an earlier run's at its divider). A hand-back that failed,
 *  was rejected or still runs delivered nothing yet, and one of a run with no report is its only
 *  trace: both listed. The one rule of the rows (the card, the tray) and the counts. */
export const isListed = (b: Block, reported: boolean): boolean =>
  !(reported && b.kind === "tool" && b.status === "ok" && isHandback(b));

/** The blocks of one part of a run that its rows list ([`isListed`]), given the `report` shown
 *  in its place; less a text block equal to it (the sub-agent's closing text is its report: not
 *  shown twice). */
function listedBlocks(blocks: readonly Block[], report: string): Block[] {
  const shown = report.trim();
  // the report is kept cut at the cap: the closing text is compared as it would be kept
  return blocks.filter(
    (b) => isListed(b, shown !== "") && !(b.kind === "text" && keptReport(b.text).trim() === shown),
  );
}

export type SubagentCounts = { toolCalls: number; filesRead: number; edits: number };

/** Tool calls, distinct files read and edit-kind calls among `blocks` (a run's listed rows,
 *  [`listedRows`], for the card and the tray). */
export function subagentCounts(blocks: readonly Block[]): SubagentCounts {
  const tools = blocks.filter((b): b is ToolBlock => b.kind === "tool");
  const read = new Set<string>();
  for (const t of tools) {
    if (!readsFile(t)) continue;
    // a Writer read by either route names its file in its arguments
    const rec = writerCallOf(t)?.args ?? asRecord(t.input);
    const path = rec?.file_path ?? rec?.path;
    read.add(typeof path === "string" ? path : t.id);
  }
  return {
    toolCalls: tools.length,
    filesRead: read.size,
    edits: tools.filter((t) => toolKind(t) === "edit").length,
  };
}

/** The role's display name: the registry's label, else the type as the call named it, else
 *  "Sub-agent" (a launch without a type). */
export function subagentLabel(run: SubagentSegmentData): string {
  const name = run.meta?.name || stringOf(asRecord(run.launch.input)?.subagent_type);
  return name ? roleLabelOf(run.meta?.role ?? name) : "Sub-agent";
}

/** The registry's icon key of the run's role; null for a type Writer does not define. */
export const subagentIcon = (run: SubagentSegmentData): string | null =>
  roleOf(run.meta?.role ?? run.meta?.name)?.icon ?? null;

/** The verb of the line where a run began: a resume call's run is resumed, any other started. */
export const subagentStartWord = (run: SubagentSegmentData): string =>
  toolRole(run.launch) === "resume" ? "Resumed" : "Started";

/** The short task label from the launch input (`description`), else its first prompt line. */
export function subagentTask(run: SubagentSegmentData): string {
  const rec = asRecord(run.launch.input);
  const description = stringOf(rec?.description);
  if (description) return description;
  return (
    stringOf(rec?.prompt).split("\n", 1)[0]!.trim() || primaryArg(run.launch, run.launch.input)
  );
}

/** The longest report a run keeps (the latest run's and each earlier run's), in the chat note and
 *  in the live chat alike, so a reopened chat reads like the live one. Counted in characters
 *  (code points, `Array.from`), so a cut never splits an emoji. */
export const MAX_SUBAGENT_SUMMARY_CHARS = 16 * 1024;

/** The characters of a report past the cap, or null when it fits (a string no longer than the cap
 *  in UTF-16 units fits without counting). The one measure of [`keptReport`] and [`reportCut`]. */
const overCap = (report: string): string[] | null => {
  if (report.length <= MAX_SUBAGENT_SUMMARY_CHARS) return null;
  const chars = Array.from(report);
  return chars.length > MAX_SUBAGENT_SUMMARY_CHARS ? chars : null;
};

/** A report as a run keeps it: whole up to [`MAX_SUBAGENT_SUMMARY_CHARS`] characters; a longer
 *  one cut there and ended with "…", so a cut report is one character longer than any whole one
 *  ([`reportCut`]). */
export function keptReport(report: string): string {
  const chars = overCap(report);
  return chars ? `${chars.slice(0, MAX_SUBAGENT_SUMMARY_CHARS).join("")}…` : report;
}

/** Whether a kept report was cut ([`keptReport`]): it is over the cap, by the same measure. */
export const reportCut = (report: string | undefined): boolean =>
  report !== undefined && overCap(report) !== null;

/** The cut mark's words, from the cap. */
export const REPORT_CUT_TEXT = `Report cut at ${MAX_SUBAGENT_SUMMARY_CHARS / 1024} KiB`;

/** The run's final report, the one reader of it: the `report` of its `subagent-status` (decided
 *  in Rust: the hand-back's, else the completion signal's, else a foreground launch's result),
 *  else what the chat note kept, else the sub-agent's own closing text. Never read from a tool
 *  row. */
export function subagentSummary(run: SubagentSegmentData): string {
  if (run.meta?.summary?.trim()) return run.meta.summary.trim();
  // the latest run's own closing text: never an earlier run's (before the last restart)
  const parts = runParts(run);
  const latest = parts[parts.length - 1]!.blocks;
  for (let i = latest.length - 1; i >= 0; i--) {
    const b = latest[i]!;
    if (b.kind === "text" && b.text.trim()) return b.text.trim();
  }
  return "";
}

/** The run's latest activity as one line: its last tool row, thinking or text. Empty before it did
 *  anything. */
export function subagentActivity(run: SubagentSegmentData): string {
  const last = run.children[run.children.length - 1];
  if (!last) return "";
  if (last.kind === "tool") return rowLabel(last, last.status === "running");
  if (last.kind === "thinking") return "Thinking…";
  if (last.kind === "text") return truncate(firstLine(last.text), 120);
  return "";
}

/** Elapsed milliseconds: start to end, or to `now` while it runs; null when never timed (a
 *  restored chat). */
export function subagentElapsed(run: SubagentSegmentData, now: number): number | null {
  const m = run.meta;
  if (!m || m.startedAt === null) return null;
  // a resumed run: the time of every run it had before, plus this one
  const before = (m.resumes ?? []).reduce((sum, r) => sum + (r.ms ?? 0), 0);
  return before + Math.max(0, (m.endedAt ?? now) - m.startedAt);
}

/** The run's children cut at its restarts: `[blocks of the run, then, for each resume, the resume
 *  and the blocks that followed]`. A resume whose index is past the blocks (a restored note that
 *  kept fewer) sits at the end. Without resumes: one part, no divider. */
export type RunPart = { resume: SubagentResume | null; blocks: Block[] };
export function runParts(run: SubagentSegmentData): RunPart[] {
  const cuts = (run.meta?.resumes ?? []).map((r) => ({
    r,
    at: Math.min(Math.max(r.at, 0), run.children.length),
  }));
  const parts: RunPart[] = [];
  let from = 0;
  let resume: SubagentResume | null = null;
  for (const c of cuts) {
    parts.push({ resume, blocks: run.children.slice(from, c.at) });
    from = c.at;
    resume = c.r;
  }
  parts.push({ resume, blocks: run.children.slice(from) });
  return parts;
}

/** The report a run shows at the top of its block and its tray line: the latest run's, none while
 *  it works again (the earlier ones are at their dividers). */
export const shownSummary = (run: SubagentSegmentData): string =>
  subagentState(run) === "running" ? "" : subagentSummary(run);

/** A part of a run with the report shown in its place and the rows it lists. */
export type ListedPart = RunPart & { report: string };

/** The run's parts as the card and the tray show them, the one source of their rows and counts:
 *  cut at the restarts first (`resumes[].at` counts every block), then each part listed against
 *  its own report: an earlier part's is the next part's `resume.report` (at its divider), the
 *  last part's the shown summary ([`shownSummary`]). */
export function listedParts(run: SubagentSegmentData): ListedPart[] {
  const parts = runParts(run);
  const summary = shownSummary(run);
  return parts.map((part, i) => {
    const report = i + 1 < parts.length ? (parts[i + 1]!.resume?.report ?? "") : summary;
    return { ...part, report, blocks: listedBlocks(part.blocks, report) };
  });
}

/** Nothing to open onto: no listed row and no divider. */
export const partsEmpty = (parts: readonly ListedPart[]): boolean =>
  parts.every((p) => p.blocks.length === 0 && !p.resume);

/** Every listed row of a run, in order ([`listedParts`] without the dividers). */
export const listedRows = (parts: readonly ListedPart[]): Block[] => parts.flatMap((p) => p.blocks);

const stringOf = (v: unknown): string => (typeof v === "string" ? v : "");

/** A run of the tray: the run and the turn that launched it. */
export type TrayRun = SubagentSegmentData & { state: SubagentState };

/** A turn's runs, split once per turn object (a finished turn keeps its identity). */
const runsByTurn = new WeakMap<object, SubagentSegmentData[]>();
function runsOf(turn: Turn): SubagentSegmentData[] {
  let runs = runsByTurn.get(turn);
  if (!runs) {
    runs = [...splitRuns(turn).runs.values()];
    runsByTurn.set(turn, runs);
  }
  return runs;
}

/** The runs the tray shows (spec "Sub-agent tray"): every run still going, in any turn, and every
 *  run that ended since the user's last send (it goes at their next one). A run with no end time
 *  (a restored chat) is never shown. Pure, in launch order. */
export function trayRuns(chat: Pick<Chat, "turns">): TrayRun[] {
  let lastSend = 0;
  for (const t of chat.turns) if (t.user) lastSend = t.startedAt;
  const out: TrayRun[] = [];
  for (const turn of chat.turns) {
    if (!turn.subagents) continue;
    for (const run of runsOf(turn)) {
      const state = subagentState(run);
      const endedAt = run.meta?.endedAt ?? null;
      if (state === "running" || (endedAt !== null && endedAt >= lastSend))
        out.push({ ...run, state });
    }
  }
  return out;
}
