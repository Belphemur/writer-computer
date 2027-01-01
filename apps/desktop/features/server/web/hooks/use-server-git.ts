// A server's Git for a component that shows it (`stores/server-git-store`), read for as long as it does.
import { useCallback, useEffect } from "react";
import type { GitView } from "../ipc";
import {
  dismissKeys,
  NO_GIT,
  readGit,
  runGit,
  useServerGits,
  watchGit,
  type GitJob,
} from "../stores/server-git-store";

export function useServerGit(hostId: string) {
  const git = useServerGits((s) => s[hostId]) ?? NO_GIT;
  useEffect(() => watchGit(hostId), [hostId]);
  const run = useCallback(
    (job: GitJob, work: () => Promise<GitView | null | void>) => runGit(hostId, job, work),
    [hostId],
  );
  const read = useCallback(() => readGit(hostId), [hostId]);
  const dismiss = useCallback(() => dismissKeys(hostId), [hostId]);
  return { ...git, run, read, dismiss };
}
