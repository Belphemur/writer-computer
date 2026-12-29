import { create } from "zustand";
import type { FeatureContext } from "@/lib/features/types";
import { useMemo } from "react";
import { projectClient, type ProjectDetail } from "@features/agent/web/lib/project-client";
import { appearanceOf, type ProjectAppearance } from "@features/agent/web/lib/project-appearance";
import { splitProjects } from "@features/agent/web/lib/project-archive";
import { logger } from "@/lib/logger";
import { useWorkspaceStore } from "@/stores/workspace-store";

interface ProjectsState {
  /** Non-archived projects of the open workspace, most recently used first. */
  projects: ProjectDetail[];
  /** Archived projects (they live in the archive folder), most recently used first. */
  archived: ProjectDetail[];
  /** Absolute folder path of each of those projects with its icon and color, for the sidebar
   *  badge (one Map lookup per row). */
  folderPaths: Map<string, ProjectAppearance>;
  loadedRoot: string | null;
  refresh: () => Promise<void>;
  /** The project (vault-relative path) whose "Archive project?" confirmation is open, or null.
   *  Menus and the palette set it; `ArchiveProjectDialog` renders it and clears it. */
  archiveTarget: string | null;
  setArchiveTarget: (path: string | null) => void;
  /** Palette intent: "Unarchive project..." asks the project browser to expand its Archived
   *  section. The view that owns the control reads it. */
  archivedExpanded: boolean;
  /** The project the detail view (`view === "project"`) shows; null shows the pane's current
   *  project. Set by `openProjectDetail`. */
  detailPath: string | null;
  setDetailPath: (path: string | null) => void;
  setArchivedExpanded: (v: boolean) => void;
  /** The one write of a project's icon and color (spec 4.8): `project.md` through
   *  `agent_update_project`, then the list entry is replaced by what was written. `null` removes
   *  the key. Rejects with the backend's message. */
  setAppearance: (path: string, next: ProjectAppearance) => Promise<void>;
  /** The one write of a project's default agent (`writer-project-agent`): the existing partial
   *  update; `""` removes the key. Rejects with the backend's message. */
  setProjectAgent: (path: string, agent: string) => Promise<ProjectDetail>;
  /** Replaces a listed project with a freshly read detail (the project home's read). */
  syncProject: (detail: ProjectDetail) => void;
  clear: () => void;
}

let refreshSeq = 0;

function folderPathsOf(root: string, projects: ProjectDetail[]): Map<string, ProjectAppearance> {
  return new Map(projects.map((p) => [`${root}/${p.path}`, appearanceOf(p)]));
}

/** Replaces `written` in the list it belongs to, keeping the sidebar badge map in step. */
function replacedProject(
  s: Pick<ProjectsState, "projects" | "archived" | "folderPaths">,
  written: ProjectDetail,
  root: string | null,
): Pick<ProjectsState, "projects" | "archived" | "folderPaths"> {
  const swap = (list: ProjectDetail[]) =>
    list.some((p) => p.path === written.path)
      ? list.map((p) => (p.path === written.path ? written : p))
      : list;
  const projects = swap(s.projects);
  return {
    projects,
    archived: swap(s.archived),
    folderPaths: root ? folderPathsOf(root, projects) : s.folderPaths,
  };
}

export const useProjectsStore = create<ProjectsState>((set) => ({
  projects: [],
  archived: [],
  folderPaths: new Map(),
  loadedRoot: null,
  archiveTarget: null,
  setArchiveTarget: (archiveTarget) => set({ archiveTarget }),
  archivedExpanded: false,
  detailPath: null,
  setDetailPath: (detailPath) => set({ detailPath }),
  setArchivedExpanded: (archivedExpanded) => set({ archivedExpanded }),
  refresh: async () => {
    const root = useWorkspaceStore.getState().root;
    const seq = ++refreshSeq;
    if (!root) {
      set({ projects: [], archived: [], folderPaths: new Map(), loadedRoot: null });
      return;
    }
    try {
      const { active: projects, archived } = splitProjects(await projectClient.list(true));
      // A newer refresh or a workspace switch wins over this answer.
      if (seq !== refreshSeq || useWorkspaceStore.getState().root !== root) return;
      set({
        projects,
        archived,
        folderPaths: folderPathsOf(root, projects),
        loadedRoot: root,
      });
    } catch (error) {
      logger.warn("agent", `could not list the projects: ${String(error)}`);
    }
  },
  setAppearance: async (path, next) => {
    const written = await projectClient.update(path, {
      icon: next.icon ?? "",
      color: next.color ?? "",
    });
    const root = useWorkspaceStore.getState().root;
    set((s) => replacedProject(s, written, root));
  },
  setProjectAgent: async (path, agent) => {
    const written = await projectClient.update(path, { projectAgent: agent });
    const root = useWorkspaceStore.getState().root;
    set((s) => replacedProject(s, written, root));
    return written;
  },
  syncProject: (detail) => {
    const root = useWorkspaceStore.getState().root;
    set((s) => {
      const listed =
        s.projects.some((p) => p.path === detail.path) ||
        s.archived.some((p) => p.path === detail.path);
      return listed ? replacedProject(s, detail, root) : s;
    });
  },
  clear: () => set({ projects: [], archived: [], folderPaths: new Map(), loadedRoot: null }),
}));

/** The project's declared default agent (`writer-project-agent`) when the project is listed. */
export function projectAgentOf(path: string | null): string | null {
  if (!path) return null;
  const s = useProjectsStore.getState();
  return (
    (s.projects.find((p) => p.path === path) ?? s.archived.find((p) => p.path === path))
      ?.projectAgent ?? null
  );
}

/** The icon and color of the project at a vault-relative path (none for a path that is not a
 *  listed project, such as the vault root). Selects the two strings, so a rename re-renders no
 *  icon. */
export function useProjectAppearance(path: string | null): ProjectAppearance {
  const icon = useProjectsStore((s) => appearanceOf(s.projects.find((p) => p.path === path)).icon);
  const color = useProjectsStore(
    (s) => appearanceOf(s.projects.find((p) => p.path === path)).color,
  );
  return useMemo(() => ({ icon, color }), [icon, color]);
}

/** Keeps the list in step with the open workspace: load on open and switch, drop on close.
 *  Started by the feature's activation (`dock-sync.ts`), so a turned-off feature asks the backend
 *  for nothing; the subscription is the `ctx`'s and the list is dropped on deactivate. */
export function watchProjects(ctx: FeatureContext): void {
  if (useWorkspaceStore.getState().root) void useProjectsStore.getState().refresh();
  ctx.subscribe(useWorkspaceStore, (state, prev) => {
    if (state.root === prev.root) return;
    if (state.root) void useProjectsStore.getState().refresh();
    else useProjectsStore.getState().clear();
  });
  ctx.onDispose(() => useProjectsStore.getState().clear());
}
