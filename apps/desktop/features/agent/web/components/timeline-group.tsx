import { useId, useState } from "react";
import { ArrowDown01Icon, ArrowRight01Icon } from "@hugeicons/core-free-icons";
import type { ThinkingBlock, ToolBlock } from "@features/agent/web/lib/transcript";
import { groupHeader } from "@features/agent/web/lib/timeline";
import { toolRole } from "@features/agent/web/lib/tool-kinds";
import { Ico } from "./agent-icon";
import { Spinner } from "@/components/spinner";
import { ThinkingRow } from "./thinking-row";
import { ToolRow } from "./tool-row";

/** A run of consecutive tool and thinking rows of one assistant turn. Expanded while running or
 *  while a tool waits for permission, collapsed once the turn finishes; a click overrides. */
export function TimelineGroup({
  blocks,
  running,
}: {
  blocks: (ToolBlock | ThinkingBlock)[];
  running: boolean;
}) {
  const [override, setOverride] = useState<boolean | null>(null);
  const bodyId = useId();
  const waiting = blocks.some((b) => b.kind === "tool" && b.status === "waiting");
  const open = override ?? (running || waiting);
  const live =
    running &&
    blocks.some((b) => (b.kind === "tool" ? b.status === "running" : b.endedAt === null));
  // A codemode `execute` call carries its inner calls under it (their `parentToolCallId` is the
  // execute call): they render inside its expanded row — the exact code first, then each call
  // with its own input and output — not as rows of their own here.
  const childrenOf = new Map<string, ToolBlock[]>();
  for (const b of blocks) {
    if (b.kind !== "tool" || !b.parentToolCallId) continue;
    const siblings = childrenOf.get(b.parentToolCallId) ?? [];
    siblings.push(b);
    childrenOf.set(b.parentToolCallId, siblings);
  }
  const nestedInExecute = new Set<string>();
  for (const b of blocks) {
    if (b.kind === "tool" && toolRole(b.tool) === "codemode") {
      for (const child of childrenOf.get(b.id) ?? []) nestedInExecute.add(child.id);
    }
  }
  return (
    <section data-agent-group aria-label={groupHeader(blocks, false)}>
      <button
        type="button"
        aria-expanded={open}
        aria-controls={bodyId}
        onClick={() => setOverride(!open)}
        className="flex w-full items-center gap-1.5 rounded-md px-1 py-1 text-left text-[12.5px] font-medium text-text-muted hover:text-text-primary"
      >
        {live ? <Spinner /> : <Ico icon={open ? ArrowDown01Icon : ArrowRight01Icon} />}
        <span>{groupHeader(blocks, live)}</span>
      </button>
      {open && (
        <div id={bodyId} className="ml-2 border-l border-[var(--line-subtler)] pl-1.5">
          {blocks.map((b) => {
            if (b.kind === "thinking") return <ThinkingRow key={b.id} block={b} />;
            if (nestedInExecute.has(b.id)) return null;
            return (
              <ToolRow
                key={b.id}
                block={b}
                nested={b.parentToolCallId !== null}
                childrenBlocks={toolRole(b.tool) === "codemode" ? childrenOf.get(b.id) : undefined}
              />
            );
          })}
        </div>
      )}
    </section>
  );
}
