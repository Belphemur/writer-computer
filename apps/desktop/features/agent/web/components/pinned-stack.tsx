import { useMemo } from "react";
import { Cancel01Icon } from "@hugeicons/core-free-icons";
import { useAgentStore } from "@features/agent/web/stores/agent-store";
import { cardInputOf } from "@features/agent/web/lib/block-card";
import { useCardAnswers, waitingCards } from "@features/agent/web/stores/card-answers-store";
import { removeQueuedMessage, sendAgentNow } from "@features/agent/web/hooks/agent-api";
import type { Chat, QueuedMessage } from "@features/agent/web/hooks/use-agent";
import { Ico } from "./agent-icon";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import { PermissionCard } from "./permission-card";
import { SecretCard } from "./secret-card";
import { SecretRunCard } from "./secret-run-card";
import { ChatAllowanceLine } from "./chat-allowance-line";
import { RemoteCards } from "./remote-cards";

/** Between the transcript and the composer: the open cards of the chat, its own or those of the
 *  server that runs it. Precedes the composer in DOM order (spec 3.7). */
export function PinnedStack({ chat, queued }: { chat: Chat; queued: QueuedMessage | undefined }) {
  return chat.ownershipRefused ? (
    <RemoteCards chat={chat} />
  ) : (
    <OwnStack chat={chat} queued={queued} />
  );
}

/** The permission card (first request, "+N more"), then the queued-message chip. */
function OwnStack({ chat, queued }: { chat: Chat; queued: QueuedMessage | undefined }) {
  const [first, ...rest] = chat.pendingPermissions;
  const secret = chat.secretRequest;
  const secretRun = chat.secretRun;
  const allowances = chat.secretAllowances ?? [];
  const answers = useCardAnswers((s) => s.answers);
  const answer = useCardAnswers((s) => s.answer);
  // like the permission card: once it is answered the focus is back in the composer
  const answered = (chatId: string, waitKey: string, a: string) => {
    answer(chatId, waitKey, a);
    useAgentStore.setState((s) => ({ focusComposerTick: s.focusComposerTick + 1 }));
  };
  const cards = useMemo(() => waitingCards(chat, answers), [chat, answers]);
  if (!first && !queued && !secret && !secretRun && cards.length === 0 && allowances.length === 0)
    return null;
  return (
    <div data-agent-pinned className="flex max-h-[60%] flex-col gap-2 px-3 pt-2">
      {cards.length > 0 && (
        // the cards that wait for the user (`agentToolCards`), one per wait, oldest first, above
        // the permission card (which blocks the turn and stays nearest the composer); own scroll,
        // the stack itself capped at a share of the pane, so a long review never pushes the
        // composer out
        <div data-agent-pinned-cards className="min-h-0 space-y-2 overflow-y-auto">
          {cards.map(({ block, card, waitKey }) => (
            <card.Card
              key={waitKey}
              command={card.command}
              input={block ? cardInputOf(block) : undefined}
              result={block?.output ?? null}
              chatId={chat.chatId}
              pinned
              waitKey={waitKey}
              agentWaiting={chat.cardWaits?.[waitKey] !== undefined}
              answer={null}
              onAnswer={(a) => answered(chat.chatId, waitKey, a)}
            />
          ))}
        </div>
      )}
      {secret && (
        <SecretCard
          key={secret.requestId}
          request={secret}
          waiting={chat.cardWaits?.[secret.requestId] !== undefined}
        />
      )}
      {secretRun && (
        <SecretRunCard
          key={secretRun.requestId}
          run={secretRun}
          waiting={chat.cardWaits?.[secretRun.requestId] !== undefined}
        />
      )}
      {first && (
        <PermissionCard
          key={first.requestId}
          request={first}
          more={rest.length}
          shellNote={backendOrDefault(chat.backendId).shellNote}
        />
      )}
      {allowances.map((a) => (
        <ChatAllowanceLine key={a.id} allowance={a} />
      ))}
      {queued && (
        <div
          data-agent-queued
          className="flex items-center gap-2 rounded-lg bg-[var(--surface-subtle)] px-2.5 py-1.5 text-[12px] text-text-secondary"
        >
          <span className="rounded bg-[var(--surface-selected)] px-1.5 py-0.5 text-[10.5px] font-medium">
            Queued
          </span>
          <span className="line-clamp-3 min-w-0 flex-1 break-words whitespace-pre-line">
            {queued.text}
          </span>
          <button
            type="button"
            title="Cmd+Enter"
            onClick={() => void sendAgentNow("")}
            className="rounded px-1.5 py-0.5 text-[11px] font-medium text-text-secondary hover:bg-[var(--surface-selected)] hover:text-text-primary"
          >
            Send now
          </button>
          <button
            type="button"
            aria-label="Remove queued message"
            onClick={() => void removeQueuedMessage(chat.chatId)}
            className="rounded p-0.5 text-text-muted hover:text-text-primary"
          >
            <Ico icon={Cancel01Icon} size={12} />
          </button>
        </div>
      )}
    </div>
  );
}
