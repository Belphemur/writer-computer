import { formatRelativeTime } from "@/lib/relative-time";
import {
  branchSummaryLabel,
  contextRefLabel,
  selectionLabel,
} from "@features/agent/web/lib/context-text";
import type { ChatId, ContextRef, SelectionRef } from "@features/agent/web/lib/events";
import type { UserMessage } from "@features/agent/web/lib/transcript";
import { sendAgentNow } from "@features/agent/web/hooks/agent-api";
import { Pdf02Icon } from "@hugeicons/core-free-icons";
import { Ico } from "./agent-icon";
import { isQuoteRef, splitQuotes } from "@features/agent/web/lib/inline-quote";
import { vaultLineHandlers, vaultLinkHandlers } from "./agent-links";
import { BranchHereMenu, chatLinkHandlers } from "./branch-links";
import { ChatImageThumb } from "./chat-image-thumb";
import { MessageText } from "./message-text";

/** One quoted selection: its `Name L12-18` label (a link to the note at the line) and the text. */
function QuoteBlock({ sel }: { sel: Pick<SelectionRef, "path" | "fromLine" | "toLine" | "text"> }) {
  return (
    <blockquote data-agent-selection>
      <button
        type="button"
        {...vaultLineHandlers(sel.path, sel.fromLine)}
        className="text-[11.5px] font-medium hover:underline"
      >
        {selectionLabel(sel.path, sel.fromLine, sel.toLine)}
      </button>
      <div className="whitespace-pre-wrap">{sel.text}</div>
    </blockquote>
  );
}

/** The typed message with its inline quotes (`lib/inline-quote.ts`) where they were typed, each
 *  comment under the part it is about. */
function MessageBody({ message }: { message: UserMessage }) {
  const parts = splitQuotes(message.text);
  if (!parts.some((p) => p.kind === "quote"))
    return <MessageText text={message.text} context={message.context} />;
  return (
    <>
      {parts.map((part, i) =>
        part.kind === "quote" ? (
          <div key={i} className="agent-markdown my-1.5">
            <QuoteBlock sel={part.quote} />
          </div>
        ) : part.text.trim() === "" ? null : (
          <MessageText
            key={i}
            text={part.text.replace(/^\n+|\n+$/g, "")}
            context={message.context}
          />
        ),
      )}
    </>
  );
}

export function UserTurnCard({
  message,
  steer,
  undelivered,
  chatId,
  running = false,
}: {
  /** The chat the message is in: with it the card offers "Branch from here". */
  chatId?: ChatId;
  /** Its turn is still running: the branch waits for the answer. */
  running?: boolean;
  message: UserMessage;
  steer?: boolean;
  undelivered?: boolean;
}) {
  const when = formatRelativeTime(Math.floor(message.ts / 1000));
  const images = message.context.flatMap((r) => (r.kind === "image" ? [r.path] : []));
  const documents = message.context.flatMap((r) => (r.kind === "document" ? [r.path] : []));
  // a ref without text is an inline quote's footer entry: its text is in the message, in place
  const selections = message.context.filter(
    (r): r is SelectionRef => r.kind === "selection" && !isQuoteRef(r, message.text),
  );
  const summaries = message.context.filter(
    (r): r is Extract<ContextRef, { kind: "branch-summary" }> => r.kind === "branch-summary",
  );
  const others = message.context.filter(
    (r) =>
      r.kind !== "image" &&
      r.kind !== "document" &&
      r.kind !== "selection" &&
      r.kind !== "branch-summary",
  );
  return (
    <article
      data-agent-user-turn
      {...(steer ? { "data-agent-steer": "" } : {})}
      aria-label={steer ? "Your steer message" : "Your message"}
      className="rounded-xl border border-[var(--line-subtle)] bg-[var(--surface-card)] px-3 py-2.5"
    >
      {(images.length > 0 || documents.length > 0) && (
        <div data-agent-turn-images className="mb-2 flex flex-wrap gap-1.5">
          {documents.map((path) => (
            <button
              key={path}
              type="button"
              title={path}
              data-agent-turn-pdf
              {...vaultLinkHandlers(path)}
              className="inline-flex max-w-[16rem] items-center gap-1.5 rounded-lg border border-[var(--line-subtle)] px-2 py-1 text-[12px] text-text-secondary hover:border-[var(--focus-border)]"
            >
              <Ico icon={Pdf02Icon} size={14} className="shrink-0" />
              <span className="truncate">{path.slice(path.lastIndexOf("/") + 1)}</span>
            </button>
          ))}
          {images.map((path) => (
            <button
              key={path}
              type="button"
              title={path}
              aria-label={`Open ${path.slice(path.lastIndexOf("/") + 1)}`}
              {...vaultLinkHandlers(path)}
              className="overflow-hidden rounded-lg border border-[var(--line-subtle)] hover:border-[var(--focus-border)]"
            >
              <ChatImageThumb path={path} className="size-16" />
            </button>
          ))}
        </div>
      )}
      {steer && (
        <span className="mb-1 inline-block rounded bg-[var(--surface-selected)] px-1.5 py-0.5 text-[10.5px] font-medium text-text-secondary">
          Steer
        </span>
      )}
      {undelivered && (
        <span className="mb-1 ml-1.5 inline-flex items-center gap-1.5 text-[11px] text-text-muted">
          not delivered
          <button
            type="button"
            onClick={() => void sendAgentNow(message.text)}
            className="rounded px-1.5 py-0.5 font-medium text-text-secondary hover:bg-[var(--surface-selected)] hover:text-text-primary"
          >
            Retry
          </button>
        </span>
      )}
      {selections.length > 0 && (
        // Each selection the message carried, quoted as it was sent (one look, the transcript's
        // quote style), the typed message under them. Derived from the refs, so a reopened chat
        // renders the same.
        <div data-agent-selections className="agent-markdown mb-2 space-y-1.5">
          {selections.map((sel, i) => (
            <QuoteBlock key={`${sel.path}:${sel.fromLine}-${sel.toLine}:${i}`} sel={sel} />
          ))}
        </div>
      )}
      {summaries.length > 0 && (
        // The summary the chat started from, quoted as it was sent and labelled with its parent
        // (a link to it).
        <div data-agent-summaries className="agent-markdown mb-2 space-y-1.5">
          {summaries.map((sum) => (
            <blockquote key={sum.chatId} data-agent-branch-summary>
              <button
                type="button"
                {...chatLinkHandlers(sum.chatId)}
                className="text-[11.5px] font-medium hover:underline"
              >
                {branchSummaryLabel(sum)}
              </button>
              <div className="whitespace-pre-wrap">{sum.text}</div>
            </blockquote>
          ))}
        </div>
      )}
      <div className="break-words text-[14px] leading-relaxed text-text-primary">
        <MessageBody message={message} />
      </div>
      <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px] text-text-muted">
        {others.map((ref, i) => (
          <span
            key={i}
            className="max-w-[16rem] truncate rounded-md bg-[var(--surface-subtle)] px-1.5 py-0.5"
            title={contextRefLabel(ref)}
          >
            {contextRefLabel(ref)}
          </span>
        ))}
        {others.length === 0 && message.contextLabel && (
          <span className="max-w-full truncate rounded-md bg-[var(--surface-subtle)] px-1.5 py-0.5">
            {message.contextLabel}
          </span>
        )}
        {chatId && !steer && !undelivered && (
          <BranchHereMenu
            chatId={chatId}
            userMessageId={message.messageId}
            side="user"
            running={running}
          />
        )}
        {when && <span className="ml-auto">{when}</span>}
      </div>
    </article>
  );
}
