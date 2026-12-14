import { useId, useState } from "react";
import {
  Alert02Icon,
  ArrowDown01Icon,
  ArrowRight01Icon,
  CommandLineIcon,
  Edit02Icon,
  File02Icon,
  Globe02Icon,
  Search01Icon,
  AiBrain01Icon,
  Cancel01Icon,
  Clock01Icon,
  Tick02Icon,
  ArtificialIntelligence01Icon,
  Idea01Icon,
} from "@hugeicons/core-free-icons";
import type { ToolBlock, ToolStatus } from "@features/agent/web/lib/transcript";
import {
  executeCode,
  inputJson,
  isEmptyInput,
  toolSpec,
  toolKind,
  toolRole,
  toolLabel,
  writerCommandKind,
  type ToolKind,
} from "@features/agent/web/lib/tool-kinds";
import { viaShellLabel } from "@features/agent/web/lib/shell-writer";
import { blockCard, cardInputOf } from "@features/agent/web/lib/block-card";
import { selectCardAnswer, useCardAnswers } from "@features/agent/web/stores/card-answers-store";
import { useChatId } from "@features/agent/web/lib/chat-id-context";
import { CodeText } from "@/components/diff/code-text";
import { Ico } from "./agent-icon";
import { Spinner } from "@/components/spinner";

const KIND_ICON: Record<ToolKind, typeof File02Icon> = {
  execute: CommandLineIcon,
  edit: Edit02Icon,
  read: File02Icon,
  search: Search01Icon,
  fetch: Globe02Icon,
  agent: AiBrain01Icon,
  advise: Idea01Icon,
  other: ArtificialIntelligence01Icon,
};

const STATUS_TEXT: Record<ToolStatus, string> = {
  running: "Running",
  waiting: "Waiting for permission",
  ok: "Done",
  error: "Failed",
  rejected: "Rejected",
  interrupted: "Interrupted",
};

function StatusIcon({ status }: { status: ToolStatus }) {
  if (status === "running") return <Spinner />;
  const icon =
    status === "ok"
      ? Tick02Icon
      : status === "waiting"
        ? Clock01Icon
        : status === "error"
          ? Alert02Icon
          : Cancel01Icon;
  const tone =
    status === "error"
      ? "text-[var(--agent-error)]"
      : status === "waiting"
        ? "text-[var(--agent-warn)]"
        : "text-text-icon-muted";
  return <Ico icon={icon} className={tone} />;
}

const MAX_LINES = 2000;
const HEAD_LINES = 500;

/** A script's result is often JSON: colour it with the same table as its code when it parses. */
function isJson(text: string): boolean {
  if (text.length > 64 * 1024) return false;
  try {
    JSON.parse(text);
    return true;
  } catch {
    return false;
  }
}

/** Code block that shows the first 500 lines of a >2,000 line text with "Show all" (spec 3.5). */
export function CodeBlock({ text, label }: { text: string; label: string }) {
  const [all, setAll] = useState(false);
  const lines = text.split("\n");
  const cut = !all && lines.length > MAX_LINES;
  return (
    <div>
      <pre
        aria-label={label}
        tabIndex={0}
        className="max-h-64 overflow-auto rounded-md bg-[var(--surface-subtle)] p-2 font-[var(--mono-font)] text-[12px] leading-snug whitespace-pre-wrap break-words text-text-secondary"
      >
        {cut ? lines.slice(0, HEAD_LINES).join("\n") : text}
      </pre>
      {cut && (
        <button
          type="button"
          onClick={() => setAll(true)}
          className="mt-1 text-[11px] text-text-muted underline hover:text-text-primary"
        >
          Show all {lines.length} lines
        </button>
      )}
    </div>
  );
}

export function ToolRow({
  block,
  nested,
  childrenBlocks,
}: {
  block: ToolBlock;
  nested?: boolean;
  /** The inner calls of a codemode `execute` call, always listed under its row. */
  childrenBlocks?: readonly ToolBlock[];
}) {
  const [open, setOpen] = useState(false);
  const bodyId = useId();
  const chatId = useChatId();
  const running = block.status === "running" || block.status === "waiting";
  const input = isEmptyInput(block.input) ? "" : inputJson(block.input, block.inputText);
  const emptyOutput = toolSpec(block.tool).emptyOutput;
  // a bare `writer <command>` in the shell is a call of Writer's tool by the other route (the MCP
  // server is not connected), as the backend read it: shown as that command, with its cards
  const viaShell = block.writerCommand;
  const label = viaShell
    ? viaShellLabel(viaShell, running)
    : toolLabel(block.tool, block.input, running);
  // a feature's card for a command of Writer's own server (`agentToolCards`), if one is on
  const found = blockCard(block);
  const card = found?.card;
  const answer = useCardAnswers(selectCardAnswer(chatId, found?.waitKey ?? null));
  const cardWaiting = found?.waitKey != null && answer === null;
  const cardInput = cardInputOf(block);
  const kind = viaShell ? writerCommandKind(viaShell.command) : toolKind(block.tool);
  const code = toolRole(block.tool) === "codemode" ? executeCode(block.input) : null;
  return (
    <div data-agent-tool data-status={block.status} className={nested ? "pl-4" : undefined}>
      <button
        type="button"
        aria-expanded={open}
        aria-controls={bodyId}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-2 rounded-md px-2 py-1 text-left text-[12.5px] text-text-secondary hover:bg-[var(--item-hover-bg)]"
      >
        <Ico
          icon={open ? ArrowDown01Icon : ArrowRight01Icon}
          size={12}
          className="shrink-0 text-text-icon-muted"
        />
        <Ico icon={KIND_ICON[kind]} className="shrink-0 text-text-icon-muted" />
        <span className="min-w-0 flex-1 truncate font-[var(--mono-font)]" title={label}>
          {label}
        </span>
        <span className="flex shrink-0 items-center gap-1 text-[11px] text-text-muted">
          <StatusIcon status={block.status} />
          <span className={block.status === "ok" ? "sr-only" : undefined}>
            {STATUS_TEXT[block.status]}
          </span>
        </span>
      </button>
      {(open || (childrenBlocks?.length ?? 0) > 0) && (
        <div id={bodyId} className="space-y-1.5 px-2 pb-2 pl-8">
          {open &&
            (code ? (
              // Code Mode is JavaScript: colour it with the same code editor styles the diff uses
              <CodeText
                text={code}
                fileName="script.js"
                label={`${block.tool} code`}
                className="max-h-64"
              />
            ) : (
              input && <CodeBlock text={input} label={`${block.tool} input`} />
            ))}
          {/* A Code Mode script's calls stay in view under its row, whether it is open or not:
              what ran, each opening to its own input and output on a click. */}
          {childrenBlocks && childrenBlocks.length > 0 && (
            <div data-agent-codemode-calls className="space-y-0.5">
              {childrenBlocks.map((child) => (
                <ToolRow key={child.id} block={child} nested />
              ))}
            </div>
          )}
          {/* a nested call's empty output is not shown, unless its tool has words for it */}
          {open &&
            block.output !== null &&
            (block.output !== "" || block.parentToolCallId === null || emptyOutput) && (
              <>
                {code && <p className="text-[11px] text-text-muted">Output</p>}
                {code && isJson(block.output) ? (
                  <CodeText
                    text={block.output}
                    fileName="output.json"
                    label={`${block.tool} output`}
                    className="max-h-64"
                  />
                ) : (
                  <CodeBlock
                    text={block.output || emptyOutput || "(no output)"}
                    label={`${block.tool} output`}
                  />
                )}
                {block.truncated && <p className="text-[11px] text-text-muted">Output truncated</p>}
              </>
            )}
        </div>
      )}
      {block.secretsUsed && block.secretsUsed.length > 0 && (
        <p data-agent-secrets-used className="ml-8 mt-0.5 text-[12px] text-text-muted">
          Used {block.secretsUsed.join(", ")}
        </p>
      )}
      {card && cardWaiting && (
        <p data-agent-card-waiting className="ml-8 mt-0.5 text-[12px] text-text-muted">
          {card.waitingLabel}
        </p>
      )}
      {card && !cardWaiting && (
        <card.Card
          command={card.command}
          input={cardInput}
          result={block.output}
          chatId={chatId}
          waitKey={found?.waitKey ?? null}
          answer={answer}
        />
      )}
    </div>
  );
}
