import { ConfirmDialog, describe } from "@/components/confirm-dialog";
import { useEffect, useState } from "react";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { projectClient, type ProjectClient } from "@features/agent/web/lib/project-client";
import { leaveArchivedProject } from "@features/agent/web/lib/project-actions";
import { useProjectsStore } from "@features/agent/web/stores/projects-store";

/**
 * "Archive project?" (spec 4.6): the one confirmation behind every Archive entry point (project
 * rows, the palette), rendered from the projects store's `archiveTarget`. Archive is the one
 * `client.archive` call; the dialog stays open with the backend's message when it refuses (a busy
 * chat). It never switches project, starts a chat or navigates.
 */
export function ArchiveProjectDialog({ client = projectClient }: { client?: ProjectClient }) {
  const path = useProjectsStore((s) => s.archiveTarget);
  const name = useProjectsStore((s) => s.projects.find((p) => p.path === path)?.name);
  // Where Archive moves it, from the backend (it owns the setting and the layout); null when the
  // project is already inside the archive folder, so Archive only marks it. undefined: not known yet.
  const [destination, setDestination] = useState<string | null | undefined>(undefined);
  const [destinationError, setDestinationError] = useState<string | null>(null);
  useEffect(() => {
    setDestination(undefined);
    setDestinationError(null);
    if (!path) return;
    let live = true;
    client
      .archiveDestination(path)
      .then((d) => live && setDestination(d))
      .catch((e) => live && setDestinationError(describe(e)));
    return () => {
      live = false;
    };
  }, [client, path]);
  const root = useWorkspaceRoot();
  if (!path || !root) return null;
  const label = name ?? path.split("/").pop();
  return (
    <ConfirmDialog
      key={path}
      title="Archive project?"
      confirmLabel="Archive"
      destructive
      onClose={() => useProjectsStore.getState().setArchiveTarget(null)}
      onConfirm={async () => {
        await client.archive(path, true);
        await useProjectsStore.getState().refresh();
        leaveArchivedProject(path);
      }}
    >
      {destinationError ? (
        <p role="alert" className="text-[12px] text-[var(--agent-error)]">
          {destinationError}
        </p>
      ) : (
        <p>
          {destination === undefined ? (
            <>
              Archives <strong>{label}</strong> ({path}) and hides it from the project pickers.
            </>
          ) : destination === null ? (
            <>
              Marks <strong>{label}</strong> ({path}) as archived and hides it from the project
              pickers. It is already in the archive folder, so it stays where it is.
            </>
          ) : (
            <>
              Moves <strong>{label}</strong> ({path}) to {destination} and hides it from the project
              pickers. Notes and chats move with it; Unarchive brings it back.
            </>
          )}
        </p>
      )}
    </ConfirmDialog>
  );
}
