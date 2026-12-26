import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { openPath } from "@/lib/link-activation";
import { startNewAgentChat } from "@features/agent/web/hooks/agent-api";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import {
  projectClient,
  type ManifestPreview,
  type ProjectClient,
  type ProjectDetail,
} from "@features/agent/web/lib/project-client";
import { sourceKindLabel } from "@features/agent/web/lib/project-sources";
import { useAgentStore } from "@features/agent/web/stores/agent-store";
import { useUsableBackends } from "@features/agent/web/stores/backend-usability";
import { useProjectAppearance, useProjectsStore } from "@features/agent/web/stores/projects-store";
import { Dropdown } from "@/components/dropdown/dropdown";
import { ProjectsList } from "./projects-list";
import { ProjectIconPopover } from "./project-icon-picker";
import { ProjectIcon } from "./project-icon";

function describe(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "Something went wrong.";
}

const BUTTON =
  "h-8 rounded-lg px-3 text-[13px] text-[var(--text-secondary)] hover:bg-[var(--item-hover-bg)] disabled:opacity-50";
const PRIMARY =
  "h-8 rounded-lg bg-[var(--accent)] px-3 text-[13px] font-medium text-white disabled:opacity-50";

/**
 * Project landing (spec 4.6): description, the instructions file, context sources with resolved
 * counts, recent chats and "New chat in project". `recentChats` is the slot lane 4 fills with the
 * project's saved chats; without it the project's open chats are listed.
 */
export function ProjectHome({
  projectPath,
  recentChats,
  client = projectClient,
}: {
  projectPath: string | null;
  recentChats?: ReactNode;
  client?: ProjectClient;
}) {
  const root = useWorkspaceRoot();
  const [project, setProject] = useState<ProjectDetail | null>(null);
  const [manifest, setManifest] = useState<ManifestPreview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const iconRef = useRef<HTMLButtonElement>(null);
  const appearance = useProjectAppearance(projectPath);
  const usableBackends = useUsableBackends();
  const agentOptions = useMemo(
    () => [
      { value: "", label: "Default" },
      ...usableBackends.map((b) => ({ value: b.id, label: b.label })),
    ],
    [usableBackends],
  );

  const load = useCallback(
    async (isStale: () => boolean = () => false) => {
      if (!projectPath) return;
      try {
        const detail = await client.read(projectPath);
        if (isStale()) return;
        setProject(detail);
        useProjectsStore.getState().syncProject(detail);
        setError(null);
      } catch (e) {
        if (!isStale()) setError(describe(e));
        return;
      }
      try {
        const m = await client.manifest(projectPath);
        if (!isStale()) setManifest(m);
      } catch {
        if (!isStale()) setManifest(null);
      }
    },
    [client, projectPath],
  );

  useEffect(() => {
    setProject(null);
    setManifest(null);
    setError(null);
    setPickerOpen(false);
    let stale = false;
    void load(() => stale);
    return () => {
      stale = true;
    };
  }, [load]);

  if (!projectPath) return <ProjectsList client={client} />;

  const absolute = (file: string) => (root ? `${root}/${projectPath}/${file}` : null);
  const openNote = (file: string) => {
    const path = absolute(file);
    if (path) void openPath(path, "new-tab-active", { fresh: true });
  };

  async function createAgents() {
    setBusy(true);
    try {
      await client.make({ path: projectPath!, createAgentsMd: true });
      await load();
    } catch (e) {
      setError(describe(e));
    } finally {
      setBusy(false);
    }
  }

  async function setDefaultAgent(id: string) {
    try {
      const written = await useProjectsStore.getState().setProjectAgent(projectPath!, id);
      setProject(written);
      setError(null);
    } catch (e) {
      setError(describe(e));
    }
  }

  return (
    <div data-agent-slot="project-home" className="min-h-0 flex-1 overflow-y-auto px-4 pb-4">
      <div className="relative flex items-center gap-2">
        <button
          ref={iconRef}
          type="button"
          aria-label="Change icon"
          title="Change icon…"
          aria-haspopup="dialog"
          aria-expanded={pickerOpen}
          onClick={() => setPickerOpen((o) => !o)}
          className="rounded-md p-1 hover:bg-[var(--item-hover-bg)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--focus-border)]"
        >
          <ProjectIcon icon={appearance.icon} color={appearance.color} size={18} />
        </button>
        <h2 className="min-w-0 flex-1 truncate text-[15px] font-semibold text-[var(--text-primary)]">
          {project?.name ?? projectPath.split("/").pop()}
        </h2>
        {pickerOpen ? (
          <ProjectIconPopover
            projectPath={projectPath}
            anchorRef={iconRef}
            onClose={() => setPickerOpen(false)}
          />
        ) : null}
      </div>
      <p className="truncate text-[12px] text-[var(--text-muted)]" title={projectPath}>
        {projectPath}
      </p>
      {project?.description ? (
        <p className="mt-2 text-[13px] leading-relaxed text-[var(--text-secondary)]">
          {project.description}
        </p>
      ) : null}
      {project?.agentMode === "acceptEdits" ? (
        <p className="mt-2 text-[12px] text-[var(--text-secondary)]">
          Auto-edit is on for this project (<code>writer-agent-mode</code>).
        </p>
      ) : null}
      {error ? (
        <p role="alert" className="mt-2 text-[12px] leading-relaxed text-[var(--text-primary)]">
          {error}
        </p>
      ) : null}

      {project ? (
        <section className="mt-4" aria-labelledby="project-settings">
          <h3
            id="project-settings"
            className="text-[11px] font-medium uppercase text-[var(--text-muted)]"
          >
            Settings
          </h3>
          <div className="mt-1.5 flex items-center justify-between gap-2">
            <span className="text-[13px] text-[var(--text-secondary)]">Default agent</span>
            <Dropdown
              ariaLabel="Default agent"
              value={project.projectAgent ?? ""}
              options={agentOptions}
              onChange={(id) => void setDefaultAgent(id)}
            />
          </div>
          {project.warnings.map((w) => (
            <p
              key={w}
              data-project-warning
              className="mt-1 text-[12px] leading-relaxed text-[var(--text-muted)]"
            >
              {w}
            </p>
          ))}
        </section>
      ) : null}

      <div className="mt-3 flex flex-wrap gap-2">
        <button
          type="button"
          className={PRIMARY}
          disabled={!project}
          onClick={() => startNewAgentChat(projectPath)}
        >
          New chat in project
        </button>
      </div>

      {project ? (
        <>
          <section className="mt-5" aria-labelledby="project-instructions">
            <h3
              id="project-instructions"
              className="text-[11px] font-medium uppercase text-[var(--text-muted)]"
            >
              Instructions
            </h3>
            {project.hasAgentsMd ? (
              <div className="mt-1.5 flex items-center justify-between gap-2">
                <span className="text-[13px] text-[var(--text-secondary)]">AGENTS.md</span>
                <button type="button" className={BUTTON} onClick={() => openNote("AGENTS.md")}>
                  Open
                </button>
              </div>
            ) : (
              <div className="mt-1.5 flex items-center justify-between gap-2">
                <span className="text-[13px] text-[var(--text-muted)]">No AGENTS.md yet</span>
                <button
                  type="button"
                  className={BUTTON}
                  disabled={busy}
                  onClick={() => void createAgents()}
                >
                  Create AGENTS.md
                </button>
              </div>
            )}
            {project.hasClaudeMd ? (
              <p className="mt-1 text-[12px] leading-relaxed text-[var(--text-muted)]">
                This folder also has a CLAUDE.md, which Claude Code prefers. Writer adds the
                AGENTS.md text itself when CLAUDE.md does not import it.
              </p>
            ) : null}
            <div className="mt-1 flex items-center justify-between gap-2">
              <span className="text-[13px] text-[var(--text-secondary)]">project.md</span>
              <button type="button" className={BUTTON} onClick={() => openNote("project.md")}>
                Open
              </button>
            </div>
          </section>

          <section className="mt-4" aria-labelledby="project-sources">
            <h3
              id="project-sources"
              className="text-[11px] font-medium uppercase text-[var(--text-muted)]"
            >
              Context sources
            </h3>
            <SourceList project={project} manifest={manifest} />
          </section>

          <section className="mt-4" aria-labelledby="project-chats">
            <h3
              id="project-chats"
              className="text-[11px] font-medium uppercase text-[var(--text-muted)]"
            >
              Recent chats
            </h3>
            {recentChats ?? <OpenProjectChats projectPath={projectPath} />}
          </section>
        </>
      ) : null}
    </div>
  );
}

function SourceList({
  project,
  manifest,
}: {
  project: ProjectDetail;
  manifest: ManifestPreview | null;
}) {
  const entries = manifest?.manifest.entries ?? [];
  const resolved = entries.length > 0;
  const none =
    project.inclusions.length === 0 &&
    project.unsupported.length === 0 &&
    project.webUrls.length === 0 &&
    project.youtubeUrls.length === 0;
  if (none) {
    return (
      <p className="mt-1.5 text-[13px] text-[var(--text-muted)]">
        No sources. The agent works from the folder.
      </p>
    );
  }
  return (
    <ul className="mt-1.5 grid gap-1">
      {(resolved
        ? entries.map((e) => ({
            key: `${e.kind}:${e.label}`,
            kind: e.kind,
            label: e.label,
            countText: e.countText,
            warning: e.warning,
          }))
        : project.inclusions.map((s) => ({
            key: s.raw,
            kind: s.kind,
            label: s.raw,
            countText: null,
            warning: null,
          }))
      ).map((r) => (
        <li key={r.key} className="flex items-baseline gap-2 text-[13px]">
          <span className="w-16 shrink-0 text-[12px] text-[var(--text-muted)]">
            {sourceKindLabel(r.kind)}
          </span>
          <span className="min-w-0 flex-1 truncate text-[var(--text-secondary)]" title={r.label}>
            {r.label}
          </span>
          {r.countText ? (
            <span className="shrink-0 text-[12px] text-[var(--text-muted)]">{r.countText}</span>
          ) : null}
          {r.warning ? (
            <span className="shrink-0 text-[12px] text-[var(--text-muted)]">{r.warning}</span>
          ) : null}
        </li>
      ))}
      {project.unsupported.map((u) => (
        <li key={`unsupported:${u}`} className="flex items-baseline gap-2 text-[13px]">
          <span className="w-16 shrink-0 text-[12px] text-[var(--text-muted)]">Warning</span>
          <span className="min-w-0 flex-1 truncate text-[var(--text-secondary)]" title={u}>
            {u}
          </span>
          <span className="shrink-0 text-[12px] text-[var(--text-muted)]">unsupported source</span>
        </li>
      ))}
      {[...project.webUrls, ...project.youtubeUrls].map((u) => (
        <li key={`url:${u}`} className="flex items-baseline gap-2 text-[13px]">
          <span className="w-16 shrink-0 text-[12px] text-[var(--text-muted)]">Link</span>
          <span className="min-w-0 flex-1 truncate text-[var(--text-secondary)]" title={u}>
            {u}
          </span>
          <span className="shrink-0 text-[12px] text-[var(--text-muted)]">by reference</span>
        </li>
      ))}
    </ul>
  );
}

function OpenProjectChats({ projectPath }: { projectPath: string }) {
  const chats = useAgentStore((s) => s.chats);
  const order = useAgentStore((s) => s.order);
  const ids = order.filter((id) => chats[id]?.projectPath === projectPath);
  if (ids.length === 0) {
    return <p className="mt-1.5 text-[13px] text-[var(--text-muted)]">No chats yet.</p>;
  }
  return (
    <ul className="mt-1.5">
      {ids.map((id) => (
        <li key={id}>
          <button
            type="button"
            onClick={() => useAgentStore.getState().selectChat(id)}
            className="w-full truncate rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--item-hover-bg)]"
          >
            {chats[id]?.title || "New chat"}
          </button>
        </li>
      ))}
    </ul>
  );
}
