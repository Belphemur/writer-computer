import { GitBranchIcon } from "@hugeicons/core-free-icons";
import { useMemo, useRef, useState } from "react";
import { linkHandlers, type LinkTarget } from "@/lib/link-activation";
import {
  childrenOf,
  markerSlots,
  branchPoint,
  type BranchSide,
  type MarkerSlots,
} from "@features/agent/web/lib/chat-family";
import type { ChatId, ChatSummary } from "@features/agent/web/lib/events";
import { branchAgentChat, openSavedAgentChat } from "@features/agent/web/hooks/agent-api";
import {
  useBranchOrigin,
  useBranching,
  useChatNoteMessages,
  readChatNoteMessages,
} from "@features/agent/web/hooks/use-agent";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { RowMenu } from "@/components/row-menu";

/** The link to another chat: a click opens it in the pane, a middle click and Cmd/Ctrl+click open
 *  it in a tab behind (`link-activation.ts`, the one implementation of link gestures). */
export function chatLinkTarget(chatId: ChatId): LinkTarget {
  return {
    kind: "custom",
    open: (intent) =>
      void openSavedAgentChat(chatId, { background: intent === "new-tab-background" }),
  };
}

export function chatLinkHandlers(chatId: ChatId) {
  return linkHandlers(chatLinkTarget(chatId));
}

function dateOf(ms: number | undefined): string {
  return ms ? new Date(ms).toLocaleDateString(undefined, { month: "short", day: "numeric" }) : "";
}

const LINK = "font-medium text-text-secondary hover:underline";

/** The top of a branched chat's transcript: "Branched from <parent title> · <date>". */
export function BranchedFromHeader({
  chatId,
  className = "px-1",
}: {
  chatId: ChatId;
  className?: string;
}) {
  const origin = useBranchOrigin(chatId);
  const parent = useChatFamilyStore((s) => (origin ? s.byId[origin.parentId] : undefined));
  if (!origin) return null;
  const when = dateOf(origin.branchedAt);
  return (
    <p data-agent-branched-from className={`${className} text-[12px] text-text-muted`}>
      Branched from{" "}
      <button
        type="button"
        data-agent-branch-link
        {...chatLinkHandlers(origin.parentId)}
        className={LINK}
      >
        {parent?.title ?? "earlier chat"}
      </button>
      {when && ` · ${when}`}
    </p>
  );
}

/** "Branched → <child title>" markers, one per child, at the point it branched. */
export function BranchMarkers({ chats }: { chats: readonly ChatSummary[] }) {
  if (chats.length === 0) return null;
  return (
    <>
      {chats.map((c) => (
        <p key={c.chatId} data-agent-branch-marker className="px-1 text-[12px] text-text-muted">
          Branched →{" "}
          <button
            type="button"
            data-agent-branch-link
            {...chatLinkHandlers(c.chatId)}
            className={LINK}
          >
            {c.title}
          </button>
          {c.branchedAt ? ` · ${dateOf(c.branchedAt)}` : ""}
        </p>
      ))}
    </>
  );
}

const NO_MESSAGES: never[] = [];

/** Where this chat's markers sit: derived from the family store's chats and the note's messages. */
export function useMarkerSlots(chatId: ChatId): MarkerSlots {
  const byId = useChatFamilyStore((s) => s.byId);
  const messages = useChatNoteMessages(chatId) ?? NO_MESSAGES;
  return useMemo(
    () => markerSlots(childrenOf(Object.values(byId), chatId), messages),
    [byId, chatId, messages],
  );
}

/** The menu of a message: "Branch from here", a new chat from a summary of this chat. On a user
 *  message the summary ends with that message (its answer left out); on the answer (the turn
 *  footer) it runs to the end of that message. Unavailable while the turn runs and while a
 *  summary is being written. */
export function BranchHereMenu({
  chatId,
  userMessageId,
  side,
  running,
}: {
  chatId: ChatId;
  /** The user message that opened the turn. */
  userMessageId: string;
  side: BranchSide;
  running: boolean;
}) {
  const [open, setOpen] = useState(false);
  /** The branch point, read when the menu opens (not at every render, not subscribed: there is a
   *  menu on every message); null: the message is not in the note yet, nothing to branch from. */
  const [upTo, setUpTo] = useState<string | null>(null);
  const anchor = useRef<HTMLButtonElement>(null);
  const branching = useBranching();
  return (
    <>
      <button
        ref={anchor}
        type="button"
        aria-label={side === "user" ? "Message actions" : "Answer actions"}
        aria-expanded={open}
        data-agent-message-menu
        onClick={() => {
          if (!open) {
            const messages = readChatNoteMessages(chatId);
            setUpTo(messages ? branchPoint(messages, userMessageId, side) : null);
          }
          setOpen((o) => !o);
        }}
        className="rounded px-1.5 py-0.5 font-medium hover:bg-[var(--surface-selected)] hover:text-text-primary"
      >
        ···
      </button>
      {open && (
        <RowMenu
          label={side === "user" ? "Message actions" : "Answer actions"}
          anchorRef={anchor}
          onClose={() => setOpen(false)}
          items={[
            {
              id: "branch-from-here",
              label: "Branch from here",
              icon: GitBranchIcon,
              disabled: running || branching !== null || upTo === null,
              busy: branching?.chatId === chatId,
              onSelect: () => void branchAgentChat(chatId, { upTo }),
            },
          ]}
        />
      )}
    </>
  );
}
