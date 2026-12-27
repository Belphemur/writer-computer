import { Dropdown } from "@/components/dropdown/dropdown";
import { newestQuestion } from "@/lib/newest";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useHoverTooltip } from "@/components/hover-tooltip";
import { openPath } from "@/lib/link-activation";
import { useSetting } from "@/hooks/use-settings";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { branchAgentChat, regenerateAgentChatTitle } from "@features/agent/web/hooks/agent-api";
import { useBranching } from "@features/agent/web/hooks/use-agent";
import {
  adoptSummary,
  applyOwnershipRefusal,
  discardDeletedChat,
  isOwnershipRefusal,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { nestChats } from "@features/agent/web/lib/chat-family";
import {
  canRegenerateTitle,
  NOTHING_TO_TITLE_TEXT,
  refusalText,
  type RegenerateOutcome,
} from "@features/agent/web/lib/auto-title";
import { parseChatNote, transcriptMarkdown } from "@features/agent/web/lib/chat-note";
import {
  chatNoteAbsPath,
  cleanupCandidates,
  filterChats,
  groupByProject,
  projectLabel,
  projectsOf,
  type HistorySort,
} from "@features/agent/web/lib/chat-history";
import {
  chatHistoryClient,
  type ChatAction,
  type ChatHistoryClient,
} from "@features/agent/web/lib/chat-history-client";
import type { ChatSummary } from "@features/agent/web/lib/events";
import {
  canMoveChatToServer,
  hasMoveHost,
  moveRemoteChatToServer,
  onMoveAvailabilityChanged,
  oncePerOwner,
  routeRemoteChatAction,
} from "@features/agent/web/stores/remote-chat";
import { onChatReturned } from "@/lib/features/remote-chats";
import { formatRelativeTime } from "@/lib/relative-time";
import {
  AiMagicIcon,
  Archive01Icon,
  ArchiveRestoreIcon,
  Copy01Icon,
  Delete02Icon,
  FolderOpenIcon,
  GitBranchIcon,
  PencilEdit01Icon,
  PinIcon,
  PinOffIcon,
  PlayIcon,
  ServerStack01Icon,
} from "@hugeicons/core-free-icons";
import { RowMenu, type RowMenuItem } from "@/components/row-menu";
import { Spinner } from "@/components/spinner";
import { ProjectPathIcon } from "./project-icon";

function describe(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "Something went wrong.";
}

const SMALL =
  "h-6 rounded-md px-1.5 text-[12px] text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)] hover:text-[var(--text-primary)]";
const FIELD =
  "h-8 rounded-lg border border-transparent bg-[var(--surface-input)] px-2 text-[13px] text-[var(--text-secondary)] outline-none focus:border-[var(--focus-border)]";

/** "Regenerate title" on one row: asking to replace a title of the user's, running, or failed. */
type RegenState = { phase: "confirm" } | { phase: "running" } | { phase: "error"; message: string };

type RowProps = {
  chat: ChatSummary;
  /** 0, or how deep a branch sits under its parent. */
  depth: number;
  now: number;
  renaming: boolean;
  confirmingDelete: boolean;
  regen: RegenState | undefined;
  menuOpen: boolean;
  onOpen: () => void;
  onBranch: () => void;
  /** A summary is being written for a branch: no second one starts. */
  branching: boolean;
  /** This chat is the one being summarized: the entry shows a spinner. */
  summarizing: boolean;
  /** This chat is being moved to a host: the menu item shows busy and refuses a second click. */
  moving?: boolean;
  onAction: (action: ChatAction, title?: string) => void;
  /** Move a locally-owned chat to the configured host. */
  canMoveToServer?: boolean;
  onMoveToServer?: () => void;
  onStartRename: () => void;
  onCancelRename: () => void;
  onAskDelete: (on: boolean) => void;
  onReveal: () => void;
  onCopy: () => void;
  onRegenerate: () => void;
  onConfirmRegenerate: () => void;
  onDismissRegen: () => void;
  onMenu: (open: boolean) => void;
};

/** The ONE list of per-chat actions, shown by the row's "..." and right-click menu. */
function rowActions(p: RowProps): RowMenuItem[] {
  const { chat } = p;
  const regenerating = p.regen?.phase === "running";
  const noTitleInput = !canRegenerateTitle(chat);
  return [
    { id: "resume", label: "Resume", icon: PlayIcon, onSelect: p.onOpen },
    { id: "rename", label: "Rename", icon: PencilEdit01Icon, onSelect: p.onStartRename },
    {
      id: "branch",
      label: "Branch",
      icon: GitBranchIcon,
      onSelect: p.onBranch,
      disabled: p.branching,
      busy: p.summarizing,
    },
    {
      id: "pin",
      label: chat.pinned ? "Unpin" : "Pin",
      icon: chat.pinned ? PinOffIcon : PinIcon,
      onSelect: () => p.onAction(chat.pinned ? "unpin" : "pin"),
    },
    {
      id: "archive",
      label: chat.archived ? "Unarchive" : "Archive",
      icon: chat.archived ? ArchiveRestoreIcon : Archive01Icon,
      onSelect: () => p.onAction(chat.archived ? "unarchive" : "archive"),
    },
    {
      id: "regenerate",
      label: "Regenerate title",
      icon: AiMagicIcon,
      onSelect: p.onRegenerate,
      disabled: regenerating || noTitleInput,
      hint: regenerating ? "Generating…" : noTitleInput ? NOTHING_TO_TITLE_TEXT : undefined,
    },
    ...(p.canMoveToServer
      ? [
          {
            id: "move-to-server",
            label: "Move to server",
            icon: ServerStack01Icon,
            onSelect: () => p.onMoveToServer?.(),
            disabled: p.moving,
            busy: p.moving,
          },
        ]
      : []),
    { id: "copy", label: "Copy as markdown", icon: Copy01Icon, onSelect: p.onCopy },
    { id: "reveal", label: "Reveal note", icon: FolderOpenIcon, onSelect: p.onReveal },
    { id: "delete", label: "Delete", icon: Delete02Icon, onSelect: () => p.onAskDelete(true) },
  ];
}

/** The one chat title line: title (pinned mark), a running dot when `running`, the relative date.
 *  History's rows and the new chat page's rows both draw it. */
export function ChatTitleLine({
  title,
  pinned = false,
  when,
  titleRef,
  running = false,
}: {
  title: string;
  pinned?: boolean;
  when: string | null;
  titleRef?: React.Ref<HTMLSpanElement>;
  running?: boolean;
}) {
  return (
    <div className="flex items-baseline gap-2">
      <span
        ref={titleRef}
        className="min-w-0 flex-1 truncate text-[13px] font-medium text-[var(--text-primary)]"
      >
        {pinned ? "\u{1F4CC} " : ""}
        {title}
      </span>
      {running && (
        <span
          role="img"
          aria-label="Running"
          data-agent-running
          className="size-1.5 shrink-0 self-center rounded-full bg-[var(--accent)]"
        />
      )}
      {when && <span className="shrink-0 text-[11px] text-[var(--text-muted)]">{when}</span>}
    </div>
  );
}

/** Where a branch sits under its parent (`nestChats` depth). */
export function branchIndent(depth: number): React.CSSProperties | undefined {
  return depth > 0 ? { marginLeft: `${Math.min(depth, 4) * 14}px` } : undefined;
}

/** A chat's last activity as the lists show it. */
export function chatWhen(chat: ChatSummary, now: number): string | null {
  return formatRelativeTime(Math.floor(chat.updatedAt / 1000), Math.floor(now / 1000));
}

function ChatRow(p: RowProps) {
  const { chat } = p;
  const [draft, setDraft] = useState(chat.title);
  const moreRef = useRef<HTMLButtonElement>(null);
  const titleRef = useRef<HTMLSpanElement>(null);
  const { triggerProps, tooltip } = useHoverTooltip({
    labelRef: titleRef,
    content: { title: chat.title },
  });
  const when = chatWhen(chat, p.now);
  const actions = rowActions(p);
  return (
    <li
      data-agent-history-row={chat.chatId}
      data-agent-branch-depth={p.depth || undefined}
      style={branchIndent(p.depth)}
      data-pinned={chat.pinned || undefined}
      data-archived={chat.archived || undefined}
      onContextMenu={(e) => {
        e.preventDefault();
        p.onMenu(true);
      }}
      className="group relative rounded-lg px-2 py-1.5 hover:bg-[var(--item-hover-bg)]"
    >
      {p.renaming ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            p.onAction("rename", draft);
          }}
        >
          <input
            autoFocus
            aria-label="Chat title"
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={(e) => e.key === "Escape" && p.onCancelRename()}
            className={`${FIELD} w-full`}
          />
        </form>
      ) : (
        <button
          type="button"
          {...triggerProps}
          onClick={p.onOpen}
          className="block w-full text-left"
        >
          <ChatTitleLine title={chat.title} pinned={chat.pinned} when={when} titleRef={titleRef} />
          {chat.preview && (
            <div className="truncate text-[12px] text-[var(--text-muted)]">{chat.preview}</div>
          )}
          {tooltip}
        </button>
      )}
      {p.regen?.phase === "running" && (
        <div
          role="status"
          data-agent-history-regenerating
          className="mt-1 flex items-center gap-1.5 text-[12px] text-[var(--text-muted)]"
        >
          <Spinner size={12} />
          Generating…
        </div>
      )}
      {p.regen?.phase === "error" && (
        <div className="mt-1 flex items-center gap-2 text-[12px]" role="alert">
          <span className="text-[var(--danger)]">{p.regen.message}</span>
          <button type="button" className={SMALL} onClick={p.onDismissRegen}>
            Dismiss
          </button>
        </div>
      )}
      {p.regen?.phase === "confirm" && (
        <div className="mt-1 flex items-center gap-2 text-[12px]" role="alert">
          <span className="text-[var(--text-muted)]">Replace your title?</span>
          <button type="button" className={SMALL} onClick={p.onConfirmRegenerate}>
            Replace
          </button>
          <button type="button" className={SMALL} onClick={p.onDismissRegen}>
            Cancel
          </button>
        </div>
      )}
      {p.confirmingDelete ? (
        <div className="mt-1 flex items-center gap-2 text-[12px]" role="alert">
          <span className="text-[var(--text-muted)]">Move this chat note to the Trash?</span>
          <button type="button" className={SMALL} onClick={() => p.onAction("delete")}>
            Move to Trash
          </button>
          <button type="button" className={SMALL} onClick={() => p.onAskDelete(false)}>
            Cancel
          </button>
        </div>
      ) : (
        <button
          ref={moreRef}
          type="button"
          aria-label="More actions"
          aria-haspopup="menu"
          aria-expanded={p.menuOpen}
          onClick={() => p.onMenu(!p.menuOpen)}
          className={`absolute right-1.5 top-1.5 rounded-md bg-[var(--bg-base)] px-1.5 text-[13px] leading-5 text-[var(--text-muted)] transition-opacity hover:text-[var(--text-primary)] focus-visible:opacity-100 group-hover:opacity-100 ${p.menuOpen ? "opacity-100" : "opacity-0"}`}
        >
          …
        </button>
      )}
      {p.menuOpen && (
        <RowMenu
          items={actions}
          anchorRef={moreRef}
          label={`Actions for ${chat.title}`}
          onClose={() => p.onMenu(false)}
        />
      )}
    </li>
  );
}

export type HistoryListProps = {
  /** Resume: the pane opens the chat from its note (and the CLI session when it still exists). */
  onOpen: (chat: ChatSummary) => void;
  client?: ChatHistoryClient;
  /** Start filtered to one project folder (`null` = no project); omit to show everything. */
  initialProject?: string | null;
  /** `agent.chats-keep-days`; 0 keeps forever and hides the clean-up row. */
  keepDays?: number;
  /** Absolute path of a chat note to a tab; defaults to the editor's new tab. */
  onReveal?: (chat: ChatSummary) => void;
  copyText?: (text: string) => Promise<void>;
  /** "Regenerate title" for a chat (open or not); defaults to the history client's call. */
  regenerateTitle?: (chatId: string) => Promise<RegenerateOutcome>;
  now?: () => number;
};

const ALL = "\u0000all";
const ALL_PROJECTS = [{ value: ALL, label: "All projects" }];
const SORTS = [
  { value: "updated", label: "Last updated" },
  { value: "created", label: "Created" },
];

/** Searchable chat history grouped by project (spec section 9): resume, rename, pin, archive,
 *  regenerate the title, copy as markdown, reveal the note, delete to the Trash (buttons on the
 *  row and a "..." / right-click menu with the same actions), and the keep-days clean-up. */
export function HistoryList({
  onOpen,
  client = chatHistoryClient,
  initialProject,
  keepDays = 0,
  onReveal,
  copyText = (t) => navigator.clipboard.writeText(t),
  regenerateTitle = (chatId) => client.regenerateTitle(chatId, null, null),
  now = Date.now,
}: HistoryListProps) {
  const [chats, setChats] = useState<ChatSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<HistorySort>("updated");
  const [project, setProject] = useState<string>(
    initialProject === undefined ? ALL : (initialProject ?? ""),
  );
  const branchingNow = useBranching();
  const branching = branchingNow !== null;
  const [showArchived, setShowArchived] = useState(false);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const moving = useAgentStore((s) => s.movingToServer);
  /** Whether a server is configured: asked once, and when the servers change. */
  const [moveHost, setMoveHost] = useState({ configured: false });
  /** The chat whose menu is open, when it may move there. */
  const [movable, setMovable] = useState<string | null>(null);
  const [cleaning, setCleaning] = useState<"asked" | "running" | null>(null);
  const cleanUpRuns = useRef(false);
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const [regen, setRegen] = useState<Record<string, RegenState>>({});
  // the double-click guard: one title call per chat at a time, whatever the clicks do
  const regenerating = useRef(new Set<string>());

  useEffect(() => {
    const newest = newestQuestion();
    const ask = () => {
      const isNewest = newest();
      void hasMoveHost().then((configured) => {
        if (isNewest()) setMoveHost({ configured });
      });
    };
    ask();
    const off = onMoveAvailabilityChanged(ask);
    return () => {
      newest();
      off();
    };
  }, []);

  useEffect(() => {
    const chat = moveHost.configured && chats?.find((c) => c.chatId === menuFor);
    if (!chat) return;
    let live = true;
    void canMoveChatToServer(chat).then((can) => {
      if (live) setMovable(can ? chat.chatId : null);
    });
    return () => {
      live = false;
      setMovable(null);
    };
  }, [menuFor, chats, moveHost]);

  const reload = useCallback(async () => {
    try {
      const list = await client.list({ projectPath: null, all: true, includeArchived: true });
      setChats(list);
      setError(null);
    } catch (e) {
      setError(describe(e));
    }
  }, [client]);

  useEffect(() => {
    let live = true;
    client
      .list({ projectPath: null, all: true, includeArchived: true })
      .then((list) => {
        if (live) setChats(list);
      })
      .catch((e) => {
        if (live) setError(describe(e));
      });
    return () => {
      live = false;
    };
  }, [client]);

  const visible = useMemo(() => {
    let list = chats ?? [];
    if (!showArchived) list = list.filter((c) => !c.archived);
    if (project !== ALL)
      list = list.filter((c) => c.projectPath === (project === "" ? null : project));
    return filterChats(list, query);
  }, [chats, showArchived, project, query]);
  const groups = useMemo(() => groupByProject(visible, sort), [visible, sort]);
  const projects = useMemo(() => projectsOf(chats ?? []), [chats]);
  const stale = useMemo(
    () => cleanupCandidates(chats ?? [], keepDays, now()),
    [chats, keepDays, now],
  );

  /** One action on a chat, from its row or the clean-up: a chat a reachable host owns goes through
   *  that host. Resolves to why it was refused because another device owns the chat, else null; any
   *  other failure throws. `resolve`: how the owner is found, for a pass over many chats. */
  async function perform(
    chat: ChatSummary,
    action: ChatAction,
    title?: string,
    resolve?: ReturnType<typeof oncePerOwner>,
  ): Promise<string | null> {
    const routed = await routeRemoteChatAction(chat, action, title, resolve);
    if (routed.reason) return routed.reason;
    if (!routed.handled) {
      try {
        const done = await client.action(
          chat.chatId,
          action,
          title,
          chat.owner ?? null,
          chat.ownerEpoch ?? null,
        );
        if (done) adoptSummary(done, chat.path);
      } catch (e) {
        const message = describe(e);
        if (!isOwnershipRefusal(message)) throw e;
        // an ownership refusal also takes the open pane read-only (spec 3.1)
        applyOwnershipRefusal(chat.chatId);
        return message;
      }
    }
    // a deliberate delete closes the open tab (its note is gone; nothing is saved back)
    if (action === "delete") discardDeletedChat(chat.chatId);
    return null;
  }

  async function run(chat: ChatSummary, action: ChatAction, title?: string) {
    try {
      const refused = await perform(chat, action, title);
      if (refused) {
        setError(refused);
        return;
      }
      setRenaming(null);
      setDeleting(null);
      await reload();
    } catch (e) {
      setError(describe(e));
    }
  }

  const setRegenFor = (chatId: string, state: RegenState | undefined) =>
    setRegen((all) => {
      const { [chatId]: _old, ...rest } = all;
      return state ? { ...rest, [chatId]: state } : rest;
    });

  async function regenerate(chat: ChatSummary) {
    const id = chat.chatId;
    if (regenerating.current.has(id)) return;
    regenerating.current.add(id);
    setRegenFor(id, { phase: "running" });
    try {
      const outcome = await regenerateTitle(id);
      if (outcome.status === "done") {
        adoptSummary(outcome.summary, chat.path);
        setRegenFor(id, undefined);
        await reload();
      } else {
        setRegenFor(id, {
          phase: "error",
          message: refusalText(outcome.reason, backendOrDefault(chat.backend).product),
        });
      }
    } catch (e) {
      const message = describe(e);
      if (isOwnershipRefusal(message)) applyOwnershipRefusal(id);
      setRegenFor(id, {
        phase: "error",
        message: `Could not regenerate the title: ${message}`,
      });
    } finally {
      regenerating.current.delete(id);
    }
  }

  /** A title the user chose is replaced only after one small confirmation. */
  function askRegenerate(chat: ChatSummary) {
    if (regenerating.current.has(chat.chatId)) return;
    if (chat.titleSource === "user") setRegenFor(chat.chatId, { phase: "confirm" });
    else void regenerate(chat);
  }

  /** The chats whose move was asked for here: this list says why one came back, and nothing else
   *  does (the answer and the event come in either order). */
  const [asked] = useState(() => new Set<string>());
  useEffect(
    () =>
      onChatReturned((chatId, message) => {
        if (!asked.has(chatId)) return false;
        if (message !== null) setError(message);
        return true;
      }),
    [asked],
  );

  async function moveToServer(chat: ChatSummary) {
    if (moving[chat.chatId]) return;
    asked.add(chat.chatId);
    setError(null);
    const outcome = await moveRemoteChatToServer(chat.chatId);
    if (!outcome.ok) setError(outcome.error);
    else {
      setNotice(`Moved "${chat.title}" to the server.`);
      await reload();
    }
  }

  async function copy(chat: ChatSummary) {
    try {
      const loaded = await client.load(chat.chatId);
      await copyText(transcriptMarkdown(parseChatNote(loaded.markdown)));
      setNotice("Copied the chat as markdown.");
    } catch (e) {
      setError(describe(e));
    }
  }

  async function cleanUp() {
    if (cleanUpRuns.current) return;
    cleanUpRuns.current = true;
    setCleaning("running");
    const resolve = oncePerOwner();
    let failure: string | null = null;
    let moved = 0;
    let skipped = 0;
    for (const c of stale) {
      try {
        if (await perform(c, "delete", undefined, resolve)) skipped++;
        else moved++;
      } catch (e) {
        failure = describe(e);
        setError(failure);
        break;
      }
    }
    if (failure === null) {
      const kept = skipped > 0 ? `; ${skipped} kept (owned elsewhere)` : "";
      setNotice(`Moved ${moved} old chat${moved === 1 ? "" : "s"} to the Trash${kept}.`);
    }
    cleanUpRuns.current = false;
    setCleaning(null);
    await reload();
    // a successful reload clears the error; the failed move's message must stay visible
    if (failure !== null) setError(failure);
  }

  return (
    <div data-agent-history className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-wrap items-center gap-2 border-b border-[var(--line-subtler)] p-3">
        <input
          type="search"
          aria-label="Search chats"
          placeholder="Search chats"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className={`${FIELD} min-w-0 flex-1`}
        />
        <Dropdown
          ariaLabel="Project"
          value={project}
          pinned={ALL_PROJECTS}
          options={projects.map((p) => ({ value: p ?? "", label: projectLabel(p) }))}
          onChange={setProject}
          className={FIELD}
        />
        <Dropdown
          ariaLabel="Sort"
          value={sort}
          options={SORTS}
          onChange={(by) => setSort(by as HistorySort)}
          className={FIELD}
        />
        <label className="flex items-center gap-1 text-[12px] text-[var(--text-muted)]">
          <input
            type="checkbox"
            checked={showArchived}
            onChange={(e) => setShowArchived(e.target.checked)}
          />
          Archived
        </label>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        {error && (
          <div role="alert" className="px-2 py-1 text-[12px] text-[var(--danger)]">
            {error}
          </div>
        )}
        {notice && (
          <div role="status" className="px-2 py-1 text-[12px] text-[var(--text-muted)]">
            {notice}
          </div>
        )}
        {chats === null && !error && (
          <div className="px-2 py-3 text-[13px] text-[var(--text-muted)]">Loading chats…</div>
        )}
        {chats !== null && groups.length === 0 && (
          <div data-agent-history-empty className="px-2 py-3 text-[13px] text-[var(--text-muted)]">
            {query ? "No chats match your search." : "No saved chats yet."}
          </div>
        )}
        {groups.map((g) => (
          <section key={g.projectPath ?? ""} data-agent-history-group={g.projectPath ?? ""}>
            <h2 className="flex items-center gap-1.5 px-2 pt-2 pb-1 text-[11px] font-medium text-[var(--text-muted)] uppercase">
              {g.projectPath !== null && <ProjectPathIcon path={g.projectPath} size={12} />}
              {g.label}
            </h2>
            <ul>
              {nestChats(g.chats).map(({ chat: c, depth }) => (
                <ChatRow
                  key={c.chatId}
                  chat={c}
                  depth={depth}
                  now={now()}
                  renaming={renaming === c.chatId}
                  confirmingDelete={deleting === c.chatId}
                  regen={regen[c.chatId]}
                  menuOpen={menuFor === c.chatId}
                  onMenu={(open) => setMenuFor(open ? c.chatId : null)}
                  onRegenerate={() => askRegenerate(c)}
                  onConfirmRegenerate={() => void regenerate(c)}
                  onDismissRegen={() => setRegenFor(c.chatId, undefined)}
                  onOpen={() => onOpen(c)}
                  branching={branching}
                  summarizing={branchingNow?.chatId === c.chatId}
                  onBranch={() => void branchAgentChat(c.chatId, { parentBackend: c.backend })}
                  onAction={(a, t) => void run(c, a, t)}
                  moving={moving[c.chatId] === true}
                  canMoveToServer={movable === c.chatId}
                  onMoveToServer={() => void moveToServer(c)}
                  onStartRename={() => setRenaming(c.chatId)}
                  onCancelRename={() => setRenaming(null)}
                  onAskDelete={(on) => setDeleting(on ? c.chatId : null)}
                  onReveal={() => onReveal?.(c)}
                  onCopy={() => void copy(c)}
                />
              ))}
            </ul>
          </section>
        ))}
      </div>
      {keepDays > 0 && stale.length > 0 && (
        <div
          data-agent-history-cleanup
          className="flex items-center gap-2 border-t border-[var(--line-subtler)] px-3 py-2 text-[12px]"
        >
          <span className="flex-1 text-[var(--text-muted)]">
            {stale.length} chat{stale.length === 1 ? "" : "s"} not touched for {keepDays} days.
          </span>
          {cleaning === "running" ? (
            <span role="status" className="text-[var(--text-muted)]">
              Moving to Trash…
            </span>
          ) : cleaning ? (
            <>
              <button type="button" className={SMALL} onClick={() => void cleanUp()}>
                Move {stale.length} to Trash
              </button>
              <button type="button" className={SMALL} onClick={() => setCleaning(null)}>
                Cancel
              </button>
            </>
          ) : (
            <button type="button" className={SMALL} onClick={() => setCleaning("asked")}>
              Clean up
            </button>
          )}
        </div>
      )}
    </div>
  );
}

/** The history view of the pane: `HistoryList` wired to the settings, the workspace and the
 *  editor. The pane's `HistorySlot` renders this with its own `onOpen`. */
export function HistoryPane({ onOpen }: { onOpen: (chat: ChatSummary) => void }) {
  const root = useWorkspaceRoot();
  const keepDays = Number(useSetting("agent.chats-keep-days") ?? 0);
  return (
    <HistoryList
      onOpen={onOpen}
      regenerateTitle={regenerateAgentChatTitle}
      keepDays={keepDays}
      onReveal={(c) =>
        root && void openPath(chatNoteAbsPath(root, c), "new-tab-active", { fresh: true })
      }
    />
  );
}
