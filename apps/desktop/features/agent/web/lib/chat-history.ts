/**
 * Pure view logic of the history list: search, sort, group by project, clean-up candidates.
 * No React, no IO (`web/components/history-list.tsx` renders it).
 */
import chatsFolders from "@shared/chats-folders.json";
import type { ChatSummary } from "./events";

export type HistorySort = "updated" | "created";

const DAY_MS = 24 * 60 * 60 * 1000;

/** Every whitespace-separated word must occur in the title or the first message (the same rule as
 *  the Rust `list` query). */
export function filterChats(chats: readonly ChatSummary[], query: string): ChatSummary[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [...chats];
  return chats.filter((c) => {
    const hay = `${c.title}\n${c.preview ?? ""}`.toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}

/** Pinned first, then newest by the chosen date, ties by id so the order is stable. */
export function sortChats(
  chats: readonly ChatSummary[],
  by: HistorySort,
  pinnedFirst = true,
): ChatSummary[] {
  const key = (c: ChatSummary) => (by === "created" ? c.createdAt : c.updatedAt);
  return [...chats].sort(
    (a, b) =>
      (pinnedFirst ? Number(b.pinned) - Number(a.pinned) : 0) ||
      key(b) - key(a) ||
      a.chatId.localeCompare(b.chatId),
  );
}

/** The new chat page lists the chats of its project active within this many days. */
export const RECENT_CHAT_DAYS = 14;

/** The unarchived chats of `projectPath` (null = the vault's own) last active within
 *  `RECENT_CHAT_DAYS` days of `now`, newest first (pins do not jump the queue). */
export function recentChatsOf(
  chats: readonly ChatSummary[],
  projectPath: string | null,
  now: number,
): ChatSummary[] {
  const since = now - RECENT_CHAT_DAYS * DAY_MS;
  return sortChats(
    chats.filter(
      (c) => (c.projectPath ?? null) === projectPath && !c.archived && c.updatedAt >= since,
    ),
    "updated",
    false,
  );
}

/** The vault-relative folder that holds a project's chat notes (`.chats` under the project, or
 *  `.writer/chats` for the vault's own): the scope of the project's chat search. The names are
 *  shared data (`shared/chats-folders.json`); Rust's `chats_folder_of` is pinned by the same
 *  vectors. */
export function chatsFolderOf(projectPath: string | null): string {
  return projectPath
    ? `${projectPath.replace(/\/+$/, "")}/${chatsFolders.projectDir}`
    : chatsFolders.vaultDir;
}

export type ChatGroup = {
  /** Vault-relative project folder; null for chats without a project. */
  projectPath: string | null;
  label: string;
  chats: ChatSummary[];
};

export const VAULT_GROUP_LABEL = "No project";

export function projectLabel(path: string | null): string {
  if (path === null) return VAULT_GROUP_LABEL;
  return path.split("/").filter(Boolean).pop() ?? path;
}

/** Groups in order of their most recent chat; the vault's own chats are one group. Within a group
 *  the chats keep `sortChats` order. */
export function groupByProject(chats: readonly ChatSummary[], by: HistorySort): ChatGroup[] {
  const sorted = sortChats(chats, by);
  const groups = new Map<string | null, ChatGroup>();
  for (const c of sorted) {
    const projectPath = c.projectPath ?? null;
    const g = groups.get(projectPath) ?? {
      projectPath,
      label: projectLabel(projectPath),
      chats: [],
    };
    g.chats.push(c);
    groups.set(projectPath, g);
  }
  return [...groups.values()];
}

/** Projects present in the list, for the filter menu. */
export function projectsOf(chats: readonly ChatSummary[]): (string | null)[] {
  return [...new Set(chats.map((c) => c.projectPath ?? null))].sort((a, b) =>
    projectLabel(a).localeCompare(projectLabel(b)),
  );
}

/** Chats untouched for `keepDays` days. 0 (keep forever) or less returns nothing; pinned chats
 *  are never offered. */
export function cleanupCandidates(
  chats: readonly ChatSummary[],
  keepDays: number,
  now: number,
): ChatSummary[] {
  if (!(keepDays > 0)) return [];
  const cutoff = now - keepDays * DAY_MS;
  return chats.filter((c) => !c.pinned && c.updatedAt > 0 && c.updatedAt < cutoff);
}

/** Absolute path of a chat note for `openFileFromLink` ("Reveal chat note"). */
export function chatNoteAbsPath(root: string, summary: Pick<ChatSummary, "path">): string {
  return `${root.replace(/\/+$/, "")}/${summary.path}`;
}
