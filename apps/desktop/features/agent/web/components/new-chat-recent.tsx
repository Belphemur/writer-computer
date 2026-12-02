import { useEffect, useMemo, useRef, useState } from "react";
import { useHoverTooltip } from "@/components/hover-tooltip";
import { splitByRanges, type ContentSearchHit } from "@/lib/content-search";
import { activateLink, keyIntent, linkHandlers, type LinkTarget } from "@/lib/link-activation";
import { scrollIntoScroller } from "@/lib/scroll-into";
import { agentChatsService } from "@features/agent/web/service";
import { chatLinkHandlers } from "./branch-links";
import { branchIndent, chatWhen, ChatTitleLine } from "./history-list";
import { refreshChatFamily, useAgentStore } from "@features/agent/web/stores/agent-store";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { nestChats } from "@features/agent/web/lib/chat-family";
import {
  chatsFolderOf,
  RECENT_CHAT_DAYS,
  recentChatsOf,
} from "@features/agent/web/lib/chat-history";
import type { ChatSummary } from "@features/agent/web/lib/events";
import { openSettings } from "@/hooks/editor-api";
import { useContentSearch } from "@/hooks/use-content-search";
import { useIndexReadiness } from "@/hooks/use-index-readiness";
import { isWorking } from "@features/agent/web/lib/reduce";

const PLACEHOLDER = {
  ready: "Search chats",
  building: "Search is ready once the vault is indexed",
  failed: "Search is unavailable: the index failed",
} as const;
const NO_HITS: ContentSearchHit[] = [];
/** The one content search, scoped to the chats of one project: the `chat` kind under its chats
 *  folder (any age), one short snippet per hit, no recency or similar-name extras. */
const CHAT_SEARCH = (projectPath: string | null) => ({
  kinds: ["chat"],
  folder: chatsFolderOf(projectPath),
  maxSnippets: 1,
  snippetLen: 120,
  recency: false,
  fuzzy: false,
});
const ROW =
  "block w-full rounded-lg px-2 py-1.5 text-left hover:bg-[var(--item-hover-bg)] data-[active]:bg-[var(--item-hover-bg)]";

/** A chat's dot: its turn is in flight or waits for a permission. */
function useIsRunning(chatId: string): boolean {
  return useAgentStore((s) => {
    const state = s.chats[chatId]?.state;
    return !!state && (isWorking(state) || state === "awaiting-permission");
  });
}

function RecentRow({ chat, depth, now }: { chat: ChatSummary; depth: number; now: number }) {
  const labelRef = useRef<HTMLSpanElement>(null);
  const { triggerProps, tooltip } = useHoverTooltip({
    labelRef,
    content: { title: chat.title },
  });
  const running = useIsRunning(chat.chatId);
  return (
    <li data-agent-recent-row={chat.chatId} data-agent-branch-depth={depth || undefined}>
      <button
        type="button"
        {...triggerProps}
        {...chatLinkHandlers(chat.chatId)}
        style={branchIndent(depth)}
        className={ROW}
      >
        <ChatTitleLine
          title={chat.title}
          pinned={chat.pinned}
          when={chatWhen(chat, now)}
          titleRef={labelRef}
          running={running}
        />
        {tooltip}
      </button>
    </li>
  );
}

function Snippet({ hit }: { hit: ContentSearchHit }) {
  const s = hit.snippets[0];
  if (!s) return null;
  return (
    <div data-agent-hit-snippet className="truncate text-[12px] text-[var(--text-muted)]">
      {splitByRanges(s.text, s.ranges).map((p, i) =>
        p.match ? (
          <mark key={i} className="rounded-sm bg-[var(--editor-selection-bg)] text-inherit">
            {p.text}
          </mark>
        ) : (
          <span key={i}>{p.text}</span>
        ),
      )}
    </div>
  );
}

function hitTarget(path: string): LinkTarget {
  return {
    kind: "custom",
    open: (intent) =>
      void agentChatsService.openChatNote(path, { background: intent === "new-tab-background" }),
  };
}

/** The new chat page below the composer (spec "New chat page"): the project's chats active in
 *  the last 14 days, and a search over every chat of the project. Both are the existing pieces:
 *  the chat family store History's list is read from, `ChatTitleLine` and `nestChats`, link
 *  activation, and the one content search over the index with the `chat` kind and a folder scope. */
export function NewChatRecent({
  projectPath,
  now = Date.now,
}: {
  projectPath: string | null;
  now?: () => number;
}) {
  const byId = useChatFamilyStore((s) => s.byId);
  useEffect(() => {
    void refreshChatFamily();
  }, []);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const listRef = useRef<HTMLUListElement>(null);
  const readiness = useIndexReadiness();
  const search = useContentSearch(query, readiness === "ready", CHAT_SEARCH(projectPath));
  // to the minute: a 14-day window and "2h" dates do not need the second, and the list stays memoised
  const clock = Math.floor(now() / 60_000) * 60_000;
  const recent = useMemo(
    () => nestChats(recentChatsOf(Object.values(byId), projectPath, clock)),
    [byId, projectPath, clock],
  );
  const byPath = useMemo(() => {
    const m = new Map<string, ChatSummary>();
    for (const c of Object.values(byId)) m.set(c.path, c);
    return m;
  }, [byId]);
  const hits = search.status === "ready" ? search.hits : NO_HITS;
  const searching = search.status !== "idle";

  useEffect(() => setActive(0), [hits]);
  useEffect(() => {
    const el = listRef.current?.children[active];
    if (el instanceof HTMLElement) scrollIntoScroller(el);
  }, [active, hits]);

  function onKeyDown(e: React.KeyboardEvent<HTMLInputElement>) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (hits.length === 0) return;
      e.preventDefault();
      const step = e.key === "ArrowDown" ? 1 : -1;
      setActive((i) => (i + step + hits.length) % hits.length);
    } else if (e.key === "Escape" && query !== "") {
      e.preventDefault();
      e.stopPropagation();
      setQuery("");
    } else if (e.key === "Enter") {
      const hit = hits[active];
      const intent = keyIntent(e);
      if (!hit || !intent) return;
      e.preventDefault();
      activateLink(hitTarget(hit.path), intent);
    }
  }

  return (
    <section data-agent-recent className="flex flex-1 flex-col gap-1 px-3 pt-3 pb-6">
      <input
        type="search"
        aria-label="Search chats"
        placeholder={PLACEHOLDER[readiness]}
        disabled={readiness !== "ready"}
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={onKeyDown}
        className="h-8 rounded-lg border border-transparent bg-[var(--surface-input)] px-2 text-[13px] text-[var(--text-secondary)] outline-none focus:border-[var(--focus-border)]"
      />
      {readiness !== "ready" && (
        <button
          type="button"
          data-agent-search-settings
          onClick={() => openSettings("files")}
          className="self-start rounded px-2 text-[12px] text-[var(--text-muted)] hover:text-[var(--text-primary)] hover:underline"
        >
          Search settings
        </button>
      )}
      {!searching && (
        <>
          {recent.length === 0 ? (
            <p data-agent-recent-empty className="px-2 py-2 text-[12px] text-[var(--text-muted)]">
              No chats in the last {RECENT_CHAT_DAYS} days. Search to find older ones.
            </p>
          ) : (
            <ul>
              {recent.map(({ chat, depth }) => (
                <RecentRow key={chat.chatId} chat={chat} depth={depth} now={clock} />
              ))}
            </ul>
          )}
        </>
      )}
      {search.status === "error" && (
        <p role="alert" className="px-2 py-2 text-[12px] text-[var(--danger)]">
          {search.message}
        </p>
      )}
      {(search.status === "loading" || search.status === "building") && (
        <p className="px-2 py-2 text-[12px] text-[var(--text-muted)]">Searching…</p>
      )}
      {search.status === "ready" && hits.length === 0 && (
        <p data-agent-search-empty className="px-2 py-2 text-[12px] text-[var(--text-muted)]">
          No chats match
        </p>
      )}
      {hits.length > 0 && (
        <>
          <ul ref={listRef} role="listbox" aria-label="Chats found">
            {hits.map((hit, i) => {
              const summary = byPath.get(hit.path);
              const title = summary?.title ?? hit.titleOverride ?? hit.title;
              return (
                <li
                  key={hit.path}
                  role="option"
                  aria-selected={i === active}
                  data-agent-hit={hit.path}
                  data-active={i === active || undefined}
                  className={ROW}
                  {...linkHandlers(hitTarget(hit.path))}
                  onMouseEnter={() => setActive(i)}
                >
                  <ChatTitleLine
                    title={title}
                    pinned={summary?.pinned}
                    when={summary ? chatWhen(summary, clock) : null}
                  />
                  <Snippet hit={hit} />
                </li>
              );
            })}
          </ul>
          <p data-agent-search-footer className="px-2 pt-1 text-[11px] text-[var(--text-muted)]">
            {search.status === "ready" ? search.total : hits.length}{" "}
            {search.status === "ready" && search.total === 1 ? "chat" : "chats"} · ↑↓ to move · ↵
            open
          </p>
        </>
      )}
    </section>
  );
}
