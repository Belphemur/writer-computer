// What a server's Git is, for its row in Settings and for the dialog's step: read when it is shown,
// asked again each second while the server works, and changed by one job at a time.
import { useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "@/lib/error-message";
import { newestQuestion } from "@/lib/newest";
import * as ipc from "../ipc";
import { isBusy } from "../lib/git-state";

const ASK_AGAIN_MS = 1000;
/** How many answers in a row may be missing before nobody asks any more. */
const MAX_MISSES = 5;

export type GitJob = "continue" | "check" | "add" | "sync" | "remove" | "new-key" | "token";

/** `reread`: another number reads it again (a dialog that changed it was closed). */
export function useServerGit(hostId: string, reread = 0) {
  const [view, setView] = useState<ipc.GitView | null>(null);
  const [readError, setReadError] = useState<string | null>(null);
  const [misses, setMisses] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [job, setJob] = useState<GitJob | null>(null);
  /** The truth, for a click that comes before the render. */
  const running = useRef(false);
  const [newest] = useState(() => newestQuestion());

  const read = useCallback(async () => {
    const isNewest = newest();
    try {
      const next = await ipc.gitView(hostId);
      if (!isNewest()) return;
      setView(next);
      setReadError(null);
      setMisses(0);
    } catch (e) {
      if (!isNewest()) return;
      setReadError(errorMessage(e));
      setMisses((n) => n + 1);
    }
  }, [hostId, newest]);

  useEffect(() => {
    void read();
    return () => void newest();
  }, [read, newest, reread]);

  useEffect(() => {
    if (!view || !isBusy(view) || misses > MAX_MISSES) return;
    const timer = setTimeout(() => void read(), ASK_AGAIN_MS);
    return () => clearTimeout(timer);
  }, [view, misses, read]);

  /** One job at a time: a repeated click does nothing. What it answers is what the server is now. */
  const run = useCallback(
    async (name: GitJob, work: () => Promise<ipc.GitView | null | void>) => {
      if (running.current) return;
      running.current = true;
      setJob(name);
      setError(null);
      try {
        const next = await work();
        if (next) {
          // a read that began before it knows less
          newest();
          setView(next);
        }
      } catch (e) {
        setError(errorMessage(e));
      } finally {
        running.current = false;
        setJob(null);
      }
    },
    [newest],
  );

  return { view, readError, error, setError, job, run, read };
}
