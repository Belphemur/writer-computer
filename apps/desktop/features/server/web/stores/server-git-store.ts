// What each server's Git is: one state for its row in Settings and for the dialog's step, which are open
// at the same time. It is read when one of them is shown, asked again each second while the server works,
// and changed by one job at a time. A job goes on when the dialog that began it is closed, and what it
// ends with is in the row. Once what is set up works, the deploy keys that are of no use any more are
// taken off the forge, here and nowhere else.
import { create } from "zustand";
import { errorMessage } from "@/lib/error-message";
import { newestQuestion } from "@/lib/newest";
import * as ipc from "../ipc";
import { isBusy, isSettled, keyWaits } from "../lib/git-state";

const ASK_AGAIN_MS = 1000;
/** How many answers in a row may be missing before nobody asks any more. */
const MAX_MISSES = 5;

export type GitJob = "continue" | "check" | "add" | "sync" | "remove" | "new-key" | "token";

export interface ServerGit {
  view: ipc.GitView | null;
  /** Why it could not be read, for as long as it cannot. */
  readError: string | null;
  misses: number;
  /** Why the last job failed. */
  error: string | null;
  job: GitJob | null;
  /** The deploy keys the user has to delete on a forge. */
  keysLeft: readonly ipc.KeyLeft[];
}

export const NO_GIT: ServerGit = {
  view: null,
  readError: null,
  misses: 0,
  error: null,
  job: null,
  keysLeft: [],
};

/** By the server's id. */
export const useServerGits = create<Record<string, ServerGit>>(() => ({}));

/** By the server's id: an answer that is not the newest any more says nothing. */
const newest = newestQuestion<string>();

/** Who looks at a server's Git. */
interface Watch {
  viewers: number;
  timer?: ReturnType<typeof setTimeout>;
  /** The key the last tidying was for; none any more once another key came. */
  tidied: string | null;
}
const watches = new Map<string, Watch>();

const gitOf = (id: string) => useServerGits.getState()[id] ?? NO_GIT;
const patch = (id: string, change: Partial<ServerGit>) => {
  // (nobody looks any more, and no job runs)
  if (watches.has(id)) useServerGits.setState({ [id]: { ...gitOf(id), ...change } });
};

/** Forgets a server nobody looks at and nothing runs on. */
function dropUnused(id: string) {
  const watch = watches.get(id);
  if (!watch || watch.viewers > 0 || gitOf(id).job !== null) return;
  newest(id);
  watches.delete(id);
  const others = { ...useServerGits.getState() };
  delete others[id];
  useServerGits.setState(others, true);
}

function askAgainLater(id: string) {
  const watch = watches.get(id);
  if (!watch) return;
  clearTimeout(watch.timer);
  const { view, misses } = gitOf(id);
  if (watch.viewers === 0 || !view || !isBusy(view) || misses > MAX_MISSES) return;
  watch.timer = setTimeout(() => void readGit(id), ASK_AGAIN_MS);
}

function arrived(id: string, view: ipc.GitView) {
  const watch = watches.get(id);
  // a key that is given up for what worked before is one to tidy too
  if (watch && keyWaits(view)) watch.tidied = null;
  patch(id, { view, readError: null, misses: 0 });
  askAgainLater(id);
}

export async function readGit(id: string): Promise<void> {
  if (!watches.has(id)) return;
  const isNewest = newest(id);
  try {
    const view = await ipc.gitView(id);
    if (!isNewest()) return;
    arrived(id, view);
    void tidy(id);
  } catch (e) {
    if (!isNewest()) return;
    patch(id, { readError: errorMessage(e), misses: gitOf(id).misses + 1 });
    askAgainLater(id);
  }
}

/** Somebody looks at a server's Git, until the returned function is called. */
export function watchGit(id: string): () => void {
  const watch = watches.get(id) ?? { viewers: 0, tidied: null };
  watches.set(id, watch);
  watch.viewers += 1;
  void readGit(id);
  return () => {
    watch.viewers -= 1;
    if (watch.viewers > 0) return void readGit(id);
    clearTimeout(watch.timer);
    dropUnused(id);
  };
}

/** One job at a time: a repeated click does nothing. What it answers is what the server is now. */
export async function runGit(
  id: string,
  job: GitJob,
  work: () => Promise<ipc.GitView | null | void>,
): Promise<void> {
  const watch = watches.get(id);
  if (!watch || gitOf(id).job !== null) return;
  let failed = false;
  patch(id, { job, error: null });
  try {
    const view = await work();
    if (view) {
      // a read that began before it knows less
      newest(id);
      arrived(id, view);
    }
  } catch (e) {
    failed = true;
    patch(id, { error: errorMessage(e) });
  }
  patch(id, { job: null });
  // what was refused may have been about something that is not there any more: show what is
  if (failed && watch.viewers > 0) void readGit(id);
  else void tidy(id);
  dropUnused(id);
}

/** Once for each key that is seen to work. What fails is done again at the next look. */
async function tidy(id: string) {
  const watch = watches.get(id);
  const { view, job } = gitOf(id);
  if (!watch || !view || job !== null || !isSettled(view)) return;
  const worksWith = view.status.ssh?.key?.fingerprint ?? "no key";
  if (watch.tidied === worksWith) return;
  watch.tidied = worksWith;
  try {
    patch(id, { keysLeft: await ipc.gitTidy(id, []) });
  } catch {
    watch.tidied = null;
  }
}

/** For tests: nobody looks, and no job runs. */
export function resetServerGits() {
  for (const [id, watch] of watches) {
    clearTimeout(watch.timer);
    newest(id);
  }
  watches.clear();
  useServerGits.setState({}, true);
}

export const showKeysLeft = (id: string, keysLeft: readonly ipc.KeyLeft[]) =>
  patch(id, { keysLeft });

/** The user knows. A word that does not arrive is asked for again at the next look. */
export function dismissKeys(id: string) {
  const told = gitOf(id).keysLeft.map((k) => k.public);
  patch(id, { keysLeft: [] });
  void ipc.gitTidy(id, told).catch(() => {});
}
