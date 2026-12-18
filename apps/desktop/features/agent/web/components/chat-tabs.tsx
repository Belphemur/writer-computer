import { useRef, useState } from "react";
import { confirmAction } from "@/lib/tauri";
import { Add01Icon, Alert02Icon, Cancel01Icon, GitBranchIcon } from "@hugeicons/core-free-icons";
import {
  branchAgentChat,
  closeAgentChat,
  selectAgentChat,
  startNewAgentChat,
} from "@features/agent/web/hooks/agent-api";
import {
  useActiveChatId,
  useAgentChatIds,
  useChatProjectPath,
  useChatState,
  useBranching,
  useBranchLoad,
  useChatTitle,
} from "@features/agent/web/hooks/use-agent";
import type { ChatId } from "@features/agent/web/lib/events";
import { useHoverTooltip } from "@/components/hover-tooltip";
import { getFileName } from "@/lib/paths";
import { useWheelScrollX } from "@/hooks/use-wheel-scroll-x";
import { useScrollTabIntoView } from "@/hooks/use-scroll-active-tab-into-view";
import { Ico } from "./agent-icon";
import { Spinner } from "@/components/spinner";
import { RowMenu } from "@/components/row-menu";
import { ProjectPathIcon } from "./project-icon";
import { isWorking } from "@features/agent/web/lib/reduce";

const closing = new Set<ChatId>();

/** Closes the chat, after a confirmation when it is working. One confirmation per chat is ever
 *  open: a click, a middle click or a shortcut while it is up does nothing more (the dialog is
 *  already in front of the user), and a yes closes once. The answer decides, whatever the chat's
 *  state became meanwhile. */
export async function requestCloseChat(chatId: ChatId, busy: boolean) {
  if (closing.has(chatId)) return;
  if (busy) {
    closing.add(chatId);
    try {
      const ok = await confirmAction(
        "This chat is still working. Stop it and close the chat?",
        "Close chat",
        `close-chat:${chatId}`,
      );
      if (!ok) return;
    } finally {
      closing.delete(chatId);
    }
  }
  closeAgentChat(chatId);
}

function Tab({
  id,
  active,
  index,
  count,
}: {
  id: ChatId;
  active: boolean;
  index: number;
  count: number;
}) {
  const title = useChatTitle(id);
  const projectPath = useChatProjectPath(id);
  const state = useChatState(id);
  // a branched chat waiting for its summary shows the spinner of a running turn
  const waiting = useBranchLoad(id)?.status === "loading";
  const busy = isWorking(state);
  const status =
    state === "awaiting-permission"
      ? "needs permission"
      : state === "error"
        ? "error"
        : busy || waiting
          ? "working"
          : "";
  const labelRef = useRef<HTMLSpanElement>(null);
  const [menu, setMenu] = useState(false);
  const branching = useBranching();
  const { triggerProps, tooltip } = useHoverTooltip({
    labelRef,
    content: { title, detail: projectPath ? getFileName(projectPath) : undefined },
  });
  return (
    <div
      role="tab"
      {...triggerProps}
      onContextMenu={(e) => {
        e.preventDefault();
        setMenu(true);
      }}
      id={`agent-tab-${id}`}
      aria-selected={active}
      aria-controls="agent-chat-panel"
      tabIndex={active ? 0 : -1}
      data-agent-tab
      data-tab-index={index}
      onClick={() => selectAgentChat(id)}
      onAuxClick={(e) => {
        if (e.button === 1) void requestCloseChat(id, busy || state === "awaiting-permission");
      }}
      onKeyDown={(e) => {
        const delta = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
        if (delta) {
          e.preventDefault();
          const siblings =
            e.currentTarget.parentElement?.querySelectorAll<HTMLElement>("[role=tab]");
          const next = siblings?.[(index + delta + count) % count];
          next?.focus();
          next?.click();
        } else if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          selectAgentChat(id);
        }
      }}
      className="group flex max-w-[11rem] shrink-0 cursor-default items-center gap-1.5 rounded-md px-2 py-1 text-[12.5px] text-text-muted aria-selected:bg-[var(--surface-card)] aria-selected:text-text-primary"
    >
      {(busy || waiting) && <Spinner size={12} />}
      {state === "awaiting-permission" && (
        <span
          aria-hidden="true"
          className="size-1.5 shrink-0 rounded-full bg-[var(--agent-warn)]"
        />
      )}
      {state === "error" && (
        <Ico icon={Alert02Icon} size={12} className="text-[var(--agent-error)]" />
      )}
      {projectPath && <ProjectPathIcon path={projectPath} size={12} />}
      <span ref={labelRef} className="truncate">
        {title}
      </span>
      {status && <span className="sr-only">({status})</span>}
      <button
        type="button"
        aria-label={`Close ${title}`}
        tabIndex={-1}
        onClick={(e) => {
          e.stopPropagation();
          void requestCloseChat(id, busy || state === "awaiting-permission");
        }}
        className="rounded p-0.5 opacity-0 group-hover:opacity-100 group-aria-selected:opacity-100 hover:bg-[var(--item-hover-bg)]"
      >
        <Ico icon={Cancel01Icon} size={11} />
      </button>
      {tooltip}
      {menu && (
        <RowMenu
          label={`${title} actions`}
          anchorRef={labelRef}
          onClose={() => setMenu(false)}
          items={[
            {
              id: "branch",
              label: "Branch",
              icon: GitBranchIcon,
              disabled: branching !== null,
              busy: branching?.chatId === id,
              onSelect: () => void branchAgentChat(id),
            },
          ]}
        />
      )}
    </div>
  );
}

export function ChatTabs() {
  const ids = useAgentChatIds();
  const active = useActiveChatId();
  // Any chat that becomes active (new, restored, opened, attached) scrolls into view.
  useScrollTabIntoView(active ? `#${CSS.escape(`agent-tab-${active}`)}` : null);
  const scrollRef = useRef<HTMLDivElement>(null);
  useWheelScrollX(scrollRef);
  return (
    <div className="flex shrink-0 items-center gap-1 border-b border-[var(--line-subtler)] px-2 py-1.5">
      <div
        role="tablist"
        aria-label="Chats"
        ref={scrollRef}
        data-tab-scroll
        className="flex min-w-0 flex-1 gap-1 overflow-x-auto scrollbar-none"
      >
        {ids.map((id, i) => (
          <Tab key={id} id={id} index={i} count={ids.length} active={id === active} />
        ))}
      </div>
      <button
        type="button"
        aria-label="New chat"
        title="New chat"
        onClick={() => startNewAgentChat()}
        className="rounded-md p-1 text-text-muted hover:bg-[var(--item-hover-bg)] hover:text-text-primary"
      >
        <Ico icon={Add01Icon} size={14} />
      </button>
    </div>
  );
}
