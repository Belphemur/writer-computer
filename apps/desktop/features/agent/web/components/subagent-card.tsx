import { Fragment, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useNow } from "@features/agent/web/hooks/use-now";
import { scrollIntoScroller } from "@/lib/scroll-into";
import {
  Alert02Icon,
  ArrowDown01Icon,
  ArrowRight01Icon,
  Tick02Icon,
} from "@hugeicons/core-free-icons";
import { segmentBlocks, formatDuration, type Segment } from "@features/agent/web/lib/timeline";
import { shortModelName } from "@features/agent/web/lib/model-label";
import {
  listedParts,
  listedRows,
  partsEmpty,
  type ListedPart,
  shownSummary,
  REPORT_CUT_TEXT,
  reportCut,
  subagentCounts,
  subagentElapsed,
  subagentIcon,
  subagentLabel,
  subagentStartWord,
  subagentModel,
  subagentState,
  subagentTask,
  type SubagentSegmentData,
  type SubagentState,
} from "@features/agent/web/lib/subagents";
import type { SubagentResume } from "@features/agent/web/lib/transcript";
import { readChatTurns, useChatBackendId } from "@features/agent/web/hooks/use-agent";
import { Ico } from "./agent-icon";
import { mountTurn } from "./transcript-window-registry";
import { AssistantText, MarkdownParts, renderFinishedParts } from "./assistant-text";
import { roleIcon } from "./role-icons";
import { QuestionCard } from "./question-card";
import { TimelineGroup } from "./timeline-group";
import { UserTurnCard } from "./user-turn-card";

/** Renders the segments of a turn or of a sub-agent run: text, tool/thinking groups, steer cards
 *  and sub-agent runs (a start line, and a result card once finished). One mapping for both, so a run's inside reads like the turn around it. */
export function SegmentList({
  segments,
  running,
}: {
  segments: readonly Segment[];
  running: boolean;
}) {
  return (
    <>
      {segments.map((seg) =>
        seg.kind === "steer" ? (
          <UserTurnCard
            key={seg.block.id}
            message={seg.block.message}
            steer={!seg.block.injected}
            undelivered={seg.block.undelivered}
          />
        ) : seg.kind === "text" ? (
          <AssistantText key={seg.block.id} block={seg.block} />
        ) : seg.kind === "question" ? (
          <QuestionCard key={seg.block.id} block={seg.block} />
        ) : seg.kind === "subagent" ? (
          <SubagentRun key={seg.run.id} run={seg.run} />
        ) : (
          <TimelineGroup key={seg.id} blocks={seg.blocks} running={running} />
        ),
      )}
    </>
  );
}

/** Scrolls the card of a sub-agent run into view and focuses its header (the Changes card's link to
 *  the run that made an edit). The turn of the run may be in an older page the transcript has not
 *  mounted: it is mounted first, and the card is looked for in that chat's own transcript. Does
 *  nothing when the card is not there (a restored chat that kept no runs). */
export async function revealSubagentCard(chatId: string, callId: string): Promise<void> {
  const index = readChatTurns(chatId).findIndex(
    (t) => t.subagents?.[callId] !== undefined || t.blocks.some((b) => b.id === callId),
  );
  const scroller = await mountTurn(chatId, index >= 0 ? index : Infinity);
  const card = [...(scroller?.querySelectorAll<HTMLElement>("[data-agent-subagent]") ?? [])].find(
    (el) => el.dataset.agentSubagent === callId,
  );
  if (!card) return;
  scrollIntoScroller(card, { block: "center", behavior: "smooth" });
  card.querySelector<HTMLElement>("[data-agent-subagent-head]")?.focus({ preventScroll: true });
}

export const STATE_TEXT: Record<SubagentState, string> = {
  running: "Running",
  done: "Done",
  failed: "Failed",
  stopped: "Stopped",
  interrupted: "Interrupted",
};

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** One delegated run in the transcript (spec "Sub-agent tray"): a quiet line where it started, and
 *  once it ended its result card. While it runs the tray above the composer shows it, never a
 *  live card here. */
function SubagentRun({ run }: { run: SubagentSegmentData }) {
  const label = subagentLabel(run);
  const task = subagentTask(run);
  return (
    <>
      <p data-agent-subagent-start className="px-1 text-[12px] text-text-muted">
        {subagentStartWord(run)} {label}
        {task ? `: ${task}` : ""}
      </p>
      {/* a run that works for the first time is in the tray; a resumed one keeps its card, which
          reads Running with its earlier calls above the divider (spec 3.14) */}
      {(subagentState(run) !== "running" || (run.meta?.resumes?.length ?? 0) > 0) && (
        <SubagentCard run={run} />
      )}
    </>
  );
}

/** The line height of a report (`leading-relaxed`), for its clamp in lines. */
const REPORT_LINE_EM = 1.625;

/** The fade at the foot of a clamped report (a mask, so it needs no background colour). */
const CLAMP_FADE = "linear-gradient(to bottom, black calc(100% - 2.5em), transparent)";

/**
 * A sub-agent's report (spec "Sub-agent tray", ADR 2026-12-16 "Show a sub-agent's report as a
 * rendered card ..."): its Markdown rendered by the transcript's one renderer and host (the path
 * of `AssistantText`; a selection copies the source), clamped to about 12 lines by a max height
 * with a fade (never a scroller of its own) and a "Show all" / "Show less" toggle of its own, and
 * the cut mark when the run kept only the cap of it. The one rendering of a run's report: the
 * card at the top of the block, an earlier run's at its divider and the tray line's.
 */
export function SubagentReport({
  text,
  owner,
  cut,
  lines = 12,
  dataAttr,
  className,
  id,
}: {
  text: string;
  /** The object that holds the report (the run's meta, a resume): its rendering is cached by it,
   *  as `AssistantText`'s is by its block (`renderFinishedParts`). */
  owner: object;
  /** The run kept only the first `MAX_SUBAGENT_SUMMARY_CHARS` of it. */
  cut: boolean;
  /** How many lines show while clamped. */
  lines?: number;
  dataAttr: string;
  className: string;
  id?: string;
}) {
  const parts = useMemo(() => renderFinishedParts(owner, text), [owner, text]);
  const clip = useRef<HTMLDivElement>(null);
  const [all, setAll] = useState(false);
  const [overflows, setOverflows] = useState(false);
  // measured while clamped: the report is taller than the clamp box (it reflows with the pane)
  useLayoutEffect(() => {
    const box = clip.current;
    const host = box?.firstElementChild;
    if (all || !box || !(host instanceof HTMLElement)) return;
    const measure = () => setOverflows(host.offsetHeight > box.clientHeight + 1);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    return () => observer.disconnect();
  }, [parts, all]);
  const clamped = overflows && !all;
  return (
    <div id={id} data-agent-subagent-report className={className}>
      <div
        ref={clip}
        data-agent-report-clip
        data-clamped={clamped || undefined}
        className={all ? "" : "overflow-clip text-[13px] leading-relaxed"}
        style={
          all
            ? undefined
            : {
                maxHeight: `${lines * REPORT_LINE_EM}em`,
                ...(clamped ? { maskImage: CLAMP_FADE, WebkitMaskImage: CLAMP_FADE } : {}),
              }
        }
      >
        <MarkdownParts
          parts={parts}
          source={text}
          attrs={{ [dataAttr]: "" }}
          className="agent-markdown text-[13px] leading-relaxed text-text-secondary"
        />
      </div>
      {(cut || overflows) && (
        <div className="flex items-center gap-2 pt-0.5 text-[11px] text-text-muted">
          {overflows && (
            <button
              type="button"
              data-agent-report-toggle
              aria-expanded={all}
              onClick={() => setAll(!all)}
              className="rounded-md hover:text-text-primary"
            >
              {all ? "Show less" : "Show all"}
            </button>
          )}
          {cut && <span data-agent-report-cut>{REPORT_CUT_TEXT}</span>}
        </div>
      )}
    </div>
  );
}

/** A run's listed rows, cut at its restarts by a "Resumed" divider that keeps the earlier run's
 *  report: the one list of a run's calls, in the card and in the tray. */
export function RunPartsList({
  parts,
  running,
}: {
  parts: readonly ListedPart[];
  running: boolean;
}) {
  return (
    <>
      {parts.map((part, i) => (
        <Fragment key={i}>
          {part.resume && <ResumedDivider resume={part.resume} />}
          <SegmentList segments={segmentBlocks(part.blocks)} running={running} />
        </Fragment>
      ))}
    </>
  );
}

/** Where a run was resumed (the orchestrator sent it a message): a quiet line in its call list. The
 *  report of the run before stays readable here. */
function ResumedDivider({ resume }: { resume: SubagentResume }) {
  const report = resume.report;
  const [open, setOpen] = useState(false);
  const bodyId = useId();
  return (
    <div data-agent-subagent-resumed className="space-y-1 py-0.5">
      <div className="flex items-center gap-2 text-[11.5px] text-text-muted">
        <span aria-hidden className="h-px flex-1 bg-[var(--line-subtler)]" />
        {report ? (
          <button
            type="button"
            aria-expanded={open}
            aria-controls={bodyId}
            onClick={() => setOpen(!open)}
            className="flex items-center gap-1 rounded-md hover:text-text-primary"
          >
            Resumed
            <Ico icon={open ? ArrowDown01Icon : ArrowRight01Icon} />
          </button>
        ) : (
          <span>Resumed</span>
        )}
        <span aria-hidden className="h-px flex-1 bg-[var(--line-subtler)]" />
      </div>
      {report && open && (
        <SubagentReport
          id={bodyId}
          text={report}
          owner={resume}
          cut={reportCut(report)}
          dataAttr="data-agent-subagent-earlier-report"
          className="px-1"
        />
      )}
    </div>
  );
}

/**
 * The result card of a finished run (spec "Sub-agent tray"): the header says who (the role's name
 * and icon from the registry), which model, what task, how it ended and what it did; its final
 * report is the summary and its own rows, thinking and text are inside. Collapsed; a click opens
 * it.
 */
export function SubagentCard({ run }: { run: SubagentSegmentData }) {
  const [open, setOpen] = useState(false);
  const bodyId = useId();
  const state = subagentState(run);
  const running = state === "running";
  // a running card (a resumed run) shows its live, summed time
  const now = useNow(running);
  const elapsed = subagentElapsed(run, now);
  const label = subagentLabel(run);
  const task = subagentTask(run);
  // the report of the latest run; while it works again the earlier ones are at their dividers
  const summary = shownSummary(run);
  const model = subagentModel(run);
  const backendId = useChatBackendId();
  const parts = listedParts(run);
  const counts = subagentCounts(listedRows(parts));
  // nothing to open onto: no rows and no divider (a run that only handed back says nothing more
  // under its report, and its header is no toggle; one with no report says so)
  const empty = partsEmpty(parts);
  const opens = !(empty && summary);
  // a header that opens nothing is no button, but the reveal can still focus it
  const Head = opens ? "button" : "div";
  return (
    <section
      data-agent-subagent={run.id}
      data-state={state}
      data-role={run.meta?.role ?? undefined}
      aria-label={`${label} sub-agent${task ? `: ${task}` : ""}`}
      className="rounded-lg border border-[var(--line-subtle)] bg-[var(--surface-card)]"
    >
      <Head
        data-agent-subagent-head
        {...(opens
          ? {
              type: "button" as const,
              "aria-expanded": open,
              "aria-controls": bodyId,
              onClick: () => setOpen(!open),
            }
          : { tabIndex: -1 })}
        className={`flex w-full flex-col gap-0.5 rounded-lg px-2 py-1.5 text-left ${opens ? "hover:bg-[var(--item-hover-bg)]" : "outline-none"}`}
      >
        <span className="flex w-full items-center gap-1.5 text-[12.5px]">
          <Ico
            icon={roleIcon(subagentIcon(run))}
            size={14}
            className="shrink-0 text-text-icon-muted"
          />
          <span data-agent-subagent-role className="font-medium text-text-primary">
            {label}
          </span>
          {model && (
            <span
              data-agent-subagent-model
              title={model}
              className="rounded-full bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] text-text-muted"
            >
              {shortModelName(model, backendId)}
            </span>
          )}
          <span className="ml-auto flex shrink-0 items-center gap-1 text-[11px] text-text-muted">
            {!running && (
              <Ico
                icon={state === "done" ? Tick02Icon : Alert02Icon}
                className={
                  state === "failed" ? "text-[var(--agent-error)]" : "text-text-icon-muted"
                }
              />
            )}
            <span data-agent-subagent-status>{STATE_TEXT[state]}</span>
            {elapsed !== null && (
              <span data-agent-subagent-elapsed>· {formatDuration(elapsed)}</span>
            )}
            {opens && <Ico icon={open ? ArrowDown01Icon : ArrowRight01Icon} />}
          </span>
        </span>
        {task && (
          <span
            data-agent-subagent-task
            className="truncate text-[12.5px] text-text-secondary"
            title={task}
          >
            {task}
          </span>
        )}
        <span data-agent-subagent-counts className="text-[11px] text-text-muted">
          {plural(counts.toolCalls, "tool call", "tool calls")} ·{" "}
          {plural(counts.filesRead, "file read", "files read")} ·{" "}
          {plural(counts.edits, "edit", "edits")}
        </span>
      </Head>
      {/* the report: the first thing under the header, open or closed */}
      {summary && (
        <SubagentReport
          text={summary}
          owner={run.meta ?? run.launch}
          cut={reportCut(run.meta?.summary)}
          dataAttr="data-agent-subagent-summary"
          className="px-2 pb-1.5"
        />
      )}
      {/* a run that did nothing but hand its report back has nothing more to open onto */}
      {open && opens && (
        <div id={bodyId} className="space-y-1 border-t border-[var(--line-subtler)] px-2 py-1.5">
          {empty ? (
            <p className="text-[12px] text-text-muted">No activity recorded.</p>
          ) : (
            <RunPartsList parts={parts} running={false} />
          )}
        </div>
      )}
    </section>
  );
}
