import { ShieldKeyIcon } from "@hugeicons/core-free-icons";
import type { RemoteCardBlock } from "@/lib/features/remote-chats";
import type { RemoteCard } from "@features/agent/web/lib/remote-cards";
import type { Chat } from "@features/agent/web/lib/transcript";
import {
  answerRemoteCard,
  enterRemoteSecret,
  lookAgain,
  selectRemoteCards,
  useRemoteCards,
} from "@features/agent/web/stores/remote-cards";
import { Ico } from "./agent-icon";
import { CodeBlock } from "./code-block";
import { OpenQuestion } from "./question-card";

const BUTTON =
  "rounded-md border border-[var(--line-subtle)] px-2.5 py-1 text-[12.5px] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";

const capital = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

/** The open cards of a chat a server runs, between its transcript and the composer. */
export function RemoteCards({ chat }: { chat: Chat }) {
  const cards = useRemoteCards(selectRemoteCards(chat.chatId));
  if (cards.length === 0) return null;
  const online = chat.remoteInfo?.state === "remote-online";
  return (
    <div
      data-agent-remote-cards
      className="flex max-h-[60%] flex-col gap-2 overflow-y-auto px-3 pt-2"
    >
      {cards.map((card) =>
        card.closed !== null ? (
          <p
            key={card.id}
            data-agent-remote-card="closed"
            className="break-words text-[12px] text-text-muted"
          >
            {[card.view?.title ?? card.questions?.[0]?.header, card.closed]
              .filter(Boolean)
              .join(" · ")}
          </p>
        ) : (
          <OpenCard key={card.id} chatId={chat.chatId} card={card} online={online} />
        ),
      )}
    </div>
  );
}

function OpenCard({ chatId, card, online }: { chatId: string; card: RemoteCard; online: boolean }) {
  const off = card.pending || !online;
  const status = (
    <CardStatus card={card} online={online} retry={() => lookAgain(chatId, card.id)} />
  );
  if (card.questions) {
    return (
      <div data-agent-remote-card="open">
        <OpenQuestion
          questions={card.questions}
          by={card.by}
          requestId={card.id}
          ownText={false}
          disabled={off}
          onAnswer={(drafts) =>
            void answerRemoteCard(
              chatId,
              card.id,
              drafts ? { picked: drafts.map((d) => d.picked) } : { chose: "no" },
            )
          }
        />
        {status}
      </div>
    );
  }
  const { view } = card;
  const no = view?.offers.find((o) => o.choice === "no");
  return (
    <div
      role="alert"
      data-agent-remote-card="open"
      aria-label={view?.title ?? "Permission required"}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !no || off) return;
        e.preventDefault();
        e.stopPropagation();
        void answerRemoteCard(chatId, card.id, { chose: no.choice });
      }}
      className="rounded-xl border border-[var(--agent-warn)] bg-[var(--surface-card)] p-3 text-[13px] text-text-primary"
    >
      <div className="flex items-center gap-2 font-medium">
        <Ico icon={ShieldKeyIcon} size={15} className="shrink-0 text-[var(--agent-warn)]" />
        <span className="min-w-0 break-words">{view?.title ?? "Permission required"}</span>
      </div>
      {view?.blocks.map((block, i) => (
        <CardBlock key={i} block={block} />
      ))}
      {view && (
        <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
          {view.wants.map((name) => (
            <button
              key={name}
              type="button"
              disabled={off}
              onClick={() => void enterRemoteSecret(chatId, card.id, name)}
              className={BUTTON}
            >
              Enter {name}…
            </button>
          ))}
          {view.offers.map((offer) => (
            <button
              key={JSON.stringify(offer.choice)}
              type="button"
              disabled={off}
              onClick={() => void answerRemoteCard(chatId, card.id, { chose: offer.choice })}
              className={
                offer.choice === "yes"
                  ? "rounded-md bg-[var(--accent)] px-2.5 py-1 text-[12.5px] font-medium text-[var(--bg-base)] hover:opacity-90 disabled:opacity-50"
                  : BUTTON
              }
            >
              {capital(offer.label)}
            </button>
          ))}
        </div>
      )}
      {status}
    </div>
  );
}

function CardBlock({ block }: { block: RemoteCardBlock }) {
  if (block.type === "code")
    return (
      <div className="mt-2">
        <CodeBlock text={block.text} label="Details" />
      </div>
    );
  return (
    <p
      className={`mt-1.5 whitespace-pre-line break-words ${block.type === "agent-says" ? "text-text-muted" : ""}`}
    >
      {block.type === "agent-says" && "Agent's words: "}
      {block.text}
    </p>
  );
}

function CardStatus({
  card,
  online,
  retry,
}: {
  card: RemoteCard;
  online: boolean;
  retry: () => void;
}) {
  const waits = card.pending ? "Waiting for the server…" : online ? null : "The server is offline.";
  const loading = !card.view && !card.questions && !card.problem ? "Loading…" : null;
  if (!waits && !loading && !card.problem) return null;
  return (
    <p className="mt-1.5 text-[12px] text-text-muted" data-agent-remote-card-status>
      {card.problem && (
        <span role="alert" className="text-[var(--danger)]">
          {card.problem}{" "}
        </span>
      )}
      {waits ?? loading}
      {card.problem && !card.view && !card.questions && online && (
        <button type="button" className="underline" onClick={retry}>
          Retry
        </button>
      )}
    </p>
  );
}
