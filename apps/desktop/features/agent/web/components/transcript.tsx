import { ChatIdContext } from "@features/agent/web/lib/chat-id-context";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import type { Chat } from "@features/agent/web/lib/transcript";
import { segmentTurn } from "@features/agent/web/lib/timeline";
import { BranchedFromHeader, BranchMarkers, useMarkerSlots } from "./branch-links";
import { ErrorCard } from "./error-card";
import { SegmentList } from "./subagent-card";
import { TurnChangesCard } from "./turn-changes-card";
import { TurnFooter } from "./turn-footer";
import { useCopySelection } from "@features/agent/web/hooks/use-copy-selection";
import { useStickToBottom } from "./use-stick-to-bottom";
import { UserTurnCard } from "./user-turn-card";

/** Many turns: finished ones skip layout and paint until near the viewport (spec 3.5). */
const WINDOW_AFTER_TURNS = 30;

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

export function Transcript({ chat }: { chat: Chat }) {
  const last = chat.turns[chat.turns.length - 1];
  const { scrollRef, contentRef } = useStickToBottom();
  useCopySelection(scrollRef);
  const windowed = chat.turns.length > WINDOW_AFTER_TURNS;
  const slots = useMarkerSlots(chat.chatId);
  return (
    <ChatIdContext.Provider value={chat.chatId}>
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
          {chat.turns.map((turn, i) => (
            <div
              key={turn.id}
              data-agent-turn
              className="space-y-2"
              style={
                windowed && i < chat.turns.length - 1
                  ? { contentVisibility: "auto", containIntrinsicSize: "auto 240px" }
                  : undefined
              }
            >
              {turn.user && (
                <UserTurnCard
                  message={turn.user}
                  chatId={chat.chatId}
                  running={turn.status === "running"}
                />
              )}
              {turn.user && (
                <BranchMarkers chats={slots.afterUser.get(turn.user.messageId) ?? []} />
              )}
              <SegmentList segments={segmentTurn(turn)} running={turn.status === "running"} />
              <TurnChangesCard chatId={chat.chatId} turn={turn} />
              <TurnFooter
                turn={turn}
                retry={i === chat.turns.length - 1 ? chat.retry : null}
                chatId={chat.chatId}
              />
              {turn.user && (
                <BranchMarkers chats={slots.afterTurn.get(turn.user.messageId) ?? []} />
              )}
            </div>
          ))}
          <BranchMarkers chats={slots.end} />
          {chat.banner && (
            <p role="status" data-agent-banner className="px-1 text-[12.5px] text-text-muted">
              {chat.banner}
            </p>
          )}
          {chat.localNotice && (
            <p role="status" data-agent-local-notice className="px-1 text-[12.5px] text-text-muted">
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
    </ChatIdContext.Provider>
  );
}
