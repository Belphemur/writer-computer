import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import type { ChatSummary } from "@features/agent/web/lib/events";
import type { Chat, Turn, RetryStatus } from "@features/agent/web/lib/transcript";
import { segmentTurn } from "@features/agent/web/lib/timeline";
import { finishOpenTrace, markOpen } from "@features/agent/web/lib/open-trace";
import { LIVE_TURNS, initialStart, pageStart } from "@features/agent/web/lib/transcript-window";
import { VisibilityContext, createVisibility } from "@features/agent/web/lib/visibility";
import { BranchedFromHeader, BranchMarkers, useMarkerSlots } from "./branch-links";
import { ErrorCard } from "./error-card";
import { SegmentList } from "./subagent-card";
import { TurnChangesCard } from "./turn-changes-card";
import { TurnFooter } from "./turn-footer";
import { useCopySelection } from "@features/agent/web/hooks/use-copy-selection";
import { useStickToBottom } from "./use-stick-to-bottom";
import { UserTurnCard } from "./user-turn-card";
import { registerTranscriptWindow } from "./transcript-window-registry";

/** A finished turn that is not one of the last few skips layout and paint until near the viewport
 *  (spec 3.5): whatever the number of turns. */
const DEFERRED_STYLE = { contentVisibility: "auto", containIntrinsicSize: "auto 240px" } as const;
/** The turns right under the "earlier" line are drawn in full: a skipped one is a 240px
 *  placeholder until it nears the viewport, and its true height settling above the reader can
 *  move the page. */
const UNDER_LINE_TURNS = 2;
const NO_MARKERS: readonly ChatSummary[] = [];

function lastFinalText(chat: Chat): string {
  for (let t = chat.turns.length - 1; t >= 0; t--) {
    const blocks = chat.turns[t]!.blocks;
    for (let b = blocks.length - 1; b >= 0; b--) {
      const block = blocks[b]!;
      // the answer is the main agent's: a sub-agent's text belongs to its card
      if (block.kind === "text" && block.final && !block.parentToolCallId) return block.text;
    }
  }
  return "";
}

/** One turn of the transcript. Memoised on stable props (`turn` keeps its identity while other
 *  turns change, the marker lists are the shared empty one unless a branch is there), so a delta
 *  of the running turn renders that turn alone. */
const TurnView = memo(function TurnView({
  turn,
  chatId,
  retry,
  afterUser,
  afterTurn,
  deferred,
}: {
  turn: Turn;
  chatId: string;
  retry: RetryStatus | null;
  afterUser: readonly ChatSummary[];
  afterTurn: readonly ChatSummary[];
  deferred: boolean;
}) {
  const segments = useMemo(() => segmentTurn(turn), [turn]);
  const running = turn.status === "running";
  return (
    <div data-agent-turn className="space-y-2" style={deferred ? DEFERRED_STYLE : undefined}>
      {turn.user && <UserTurnCard message={turn.user} chatId={chatId} running={running} />}
      {turn.user && <BranchMarkers chats={afterUser} />}
      <SegmentList segments={segments} running={running} />
      <TurnChangesCard chatId={chatId} turn={turn} />
      <TurnFooter turn={turn} retry={retry} chatId={chatId} />
      {turn.user && <BranchMarkers chats={afterTurn} />}
    </div>
  );
});

/** The chat's turns, the last page first (spec 3.5): older pages are mounted when the line above
 *  the first turn nears the top, and a mounted page stays. Mounted by chat (`key` = chat id): each
 *  chat has its own window, scroll and card state. */
export function Transcript({ chat }: { chat: Chat }) {
  const last = chat.turns[chat.turns.length - 1];
  const { scrollRef, contentRef } = useStickToBottom();
  useCopySelection(scrollRef);
  const slots = useMarkerSlots(chat.chatId);
  const total = chat.turns.length;
  const [first, setFirst] = useState(() => initialStart(chat.turns));
  const start = Math.min(first, Math.max(0, total - 1));
  const visibility = useMemo(createVisibility, []);
  const sentinel = useRef<HTMLButtonElement>(null);
  const keep = useRef<{ el: Element; top: number } | null>(null);
  /** Callers waiting for turns from `index` on to be drawn. */
  const waiting = useRef<{ index: number; resolve: () => void }[]>([]);
  // the latest turns and window for callbacks that outlive a render (written after commit)
  const latest = useRef({ turns: chat.turns, start });
  useLayoutEffect(() => {
    latest.current = { turns: chat.turns, start };
  });

  /** Mounts the page before the first mounted turn (or every turn from `upTo`), keeping the
   *  first mounted turn where it is on screen. */
  const showEarlier = useCallback(
    (upTo?: number): boolean => {
      const { turns, start: from } = latest.current;
      if (from === 0) return false;
      const target = upTo === undefined ? pageStart(turns, from) : upTo;
      if (target >= from) return false;
      const anchor = contentRef.current?.querySelector("[data-agent-turn]");
      if (anchor) keep.current = { el: anchor, top: anchor.getBoundingClientRect().top };
      setFirst(target);
      return true;
    },
    [contentRef],
  );

  // after the page is in: put the anchor turn back where it was (an offset read of the element
  // itself, so a browser's own scroll anchoring cannot add to it); never a pin to the bottom
  useLayoutEffect(() => {
    const kept = keep.current;
    keep.current = null;
    const scroller = scrollRef.current;
    if (kept && scroller && kept.el.isConnected) {
      scroller.scrollTop += kept.el.getBoundingClientRect().top - kept.top;
    }
    // the turns asked for are in the document now
    waiting.current = waiting.current.filter((w) => {
      if (w.index < start) return true;
      w.resolve();
      return false;
    });
  }, [start, scrollRef]);

  useEffect(() => {
    const root = scrollRef.current;
    return root ? visibility.attach(root) : undefined;
  }, [visibility, scrollRef]);
  useEffect(
    () =>
      registerTranscriptWindow(chat.chatId, {
        // resolves once the turn is committed (at once when it was already mounted)
        mount: (index) =>
          showEarlier(index)
            ? new Promise<void>((resolve) => waiting.current.push({ index, resolve }))
            : Promise.resolve(),
        scroller: () => scrollRef.current,
      }),
    [chat.chatId, showEarlier, scrollRef],
  );

  // one observer on the line above the first turn; asked again after each page, since a page
  // that leaves the line near the top has to bring the next one
  useEffect(() => {
    const root = scrollRef.current;
    const line = sentinel.current;
    if (!root || !line || typeof IntersectionObserver === "undefined") return undefined;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) showEarlier();
      },
      { root, rootMargin: "400px 0px 0px 0px" },
    );
    observer.observe(line);
    return () => observer.disconnect();
  }, [start, showEarlier, scrollRef]);

  // first commit and first paint of this chat's transcript, for the open trace (`open-trace.ts`)
  const chatId = chat.chatId;
  useLayoutEffect(() => {
    markOpen(chatId, "commit", total);
    const frame = requestAnimationFrame(() => {
      markOpen(chatId, "paint");
      finishOpenTrace(chatId);
    });
    return () => cancelAnimationFrame(frame);
    // once per mount: a mount is a chat opened or switched to
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <ChatIdContext.Provider value={chat.chatId}>
      <VisibilityContext.Provider value={visibility}>
        {/* Announced once per finished assistant text, never per delta (spec 3.7). */}
        <div className="sr-only" aria-live="polite" data-agent-live>
          {lastFinalText(chat)}
        </div>
        <div
          ref={scrollRef}
          role="log"
          aria-live="off"
          aria-label="Agent conversation"
          data-agent-transcript
          className="min-h-0 flex-1 overflow-y-auto px-3 py-3"
        >
          <div ref={contentRef} className="space-y-4">
            <BranchedFromHeader chatId={chat.chatId} />
            {start > 0 && (
              <button
                ref={sentinel}
                type="button"
                data-agent-earlier
                onClick={() => showEarlier()}
                className="block w-full px-1 py-1 text-left text-[12px] text-text-muted hover:text-text-primary"
              >
                {start} earlier {start === 1 ? "turn" : "turns"}
              </button>
            )}
            {chat.turns.slice(start).map((turn, k) => {
              const i = start + k;
              const id = turn.user?.messageId;
              return (
                <TurnView
                  key={turn.id}
                  turn={turn}
                  chatId={chat.chatId}
                  retry={i === total - 1 ? chat.retry : null}
                  afterUser={(id && slots.afterUser.get(id)) || NO_MARKERS}
                  afterTurn={(id && slots.afterTurn.get(id)) || NO_MARKERS}
                  deferred={i < total - LIVE_TURNS && !(start > 0 && i < start + UNDER_LINE_TURNS)}
                />
              );
            })}
            <BranchMarkers chats={slots.end} />
            {chat.banner && (
              <p role="status" data-agent-banner className="px-1 text-[12.5px] text-text-muted">
                {chat.banner}
              </p>
            )}
            {chat.localNotice && (
              <p
                role="status"
                data-agent-local-notice
                className="px-1 text-[12.5px] text-text-muted"
              >
                {chat.localNotice}
              </p>
            )}
            {chat.state === "starting" && !last?.blocks.length && (
              <p role="status" className="px-1 text-[12.5px] text-text-muted">
                Starting {backendOrDefault(chat.backendId).label}…
              </p>
            )}
            <ErrorCard chat={chat} />
          </div>
        </div>
      </VisibilityContext.Provider>
    </ChatIdContext.Provider>
  );
}
