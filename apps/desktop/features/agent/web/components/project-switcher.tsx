import { useEffect, useId, useMemo, useRef, useState } from "react";
import { AnchoredPopover } from "@/components/editor-area/anchored-popover";
import { ArrowDown01Icon, Folder01Icon } from "@hugeicons/core-free-icons";
import { openNewProjectDialog } from "@features/agent/web/hooks/agent-api";
import {
  chooseProject,
  openProjectDetail,
  openProjectsList,
} from "@features/agent/web/lib/project-actions";
import { VAULT_GROUP_LABEL } from "@features/agent/web/lib/chat-history";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { useProjectsStore } from "@features/agent/web/stores/projects-store";
import { Ico } from "./agent-icon";
import { ProjectActionsMenu } from "./project-actions-menu";
import { ProjectIconPopover } from "./project-icon-picker";
import { ProjectPathIcon } from "./project-icon";
import { ProjectRowLabel } from "./project-row";

/**
 * The header title as a project switcher (spec 4.6). `projectPath` is the active chat's project
 * (vault-relative folder, null = vault root). Picking a project makes it the default for new
 * chats and starts a chat in it; "No project" does the same for the vault root. The popover has
 * a filter box, "Project home" and "New project". Mounted by `ProjectSwitcherSlot` in `slots.tsx`.
 */
export function ProjectSwitcher({
  projectPath,
  onChoose = chooseProject,
}: {
  projectPath: string | null;
  /** What picking a project does: the header starts a chat in it (`chooseProject`); the new chat
   *  page moves its own unstarted chat. */
  onChoose?: (path: string | null) => void;
}) {
  const root = useWorkspaceRoot();
  const projects = useProjectsStore((s) => s.projects);
  const loadedRoot = useProjectsStore((s) => s.loadedRoot);
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState("");
  const [active, setActive] = useState(0);
  /** The project whose icon and color the picker is editing (it replaces the list popover). */
  const [pickerFor, setPickerFor] = useState<string | null>(null);
  /** The project whose "…" actions menu is open (it also replaces the list popover). */
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  const listId = useId();

  // Load the list the first time the switcher is shown for this workspace.
  useEffect(() => {
    if (root && loadedRoot !== root) void useProjectsStore.getState().refresh();
  }, [root, loadedRoot]);

  const vaultName = root ? (root.split("/").filter(Boolean).pop() ?? "Vault") : "Agent";
  const current = projects.find((p) => p.path === projectPath);
  const label = projectPath
    ? (current?.name ?? projectPath.split("/").pop() ?? projectPath)
    : vaultName;

  const options = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const rows: { key: string; path: string | null; text: string; detail: string }[] = [];
    if (
      q === "" ||
      VAULT_GROUP_LABEL.toLowerCase().includes(q) ||
      vaultName.toLowerCase().includes(q)
    ) {
      rows.push({ key: "root", path: null, text: VAULT_GROUP_LABEL, detail: "Vault root" });
    }
    for (const p of projects) {
      if (q === "" || p.name.toLowerCase().includes(q) || p.path.toLowerCase().includes(q)) {
        rows.push({ key: p.path, path: p.path, text: p.name, detail: p.path });
      }
    }
    return rows;
  }, [filter, projects, vaultName]);

  function openMenu(path: string) {
    setOpen(false);
    setFilter("");
    setMenuFor(path);
  }

  function choose(path: string | null) {
    onChoose(path);
    setOpen(false);
    setFilter("");
  }

  return (
    <div ref={wrapRef} className="relative min-w-0" data-agent-project-slot>
      <button
        type="button"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listId}
        title={projectPath ?? "Vault"}
        onClick={() => {
          setOpen((o) => !o);
          setActive(0);
        }}
        className="flex min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 text-[13px] font-medium text-text-primary hover:bg-[var(--item-hover-bg)]"
      >
        {projectPath ? (
          <ProjectPathIcon path={projectPath} />
        ) : (
          <Ico icon={Folder01Icon} size={14} className="shrink-0 text-text-icon-muted" />
        )}
        <span className="truncate">{label}</span>
        <Ico icon={ArrowDown01Icon} size={12} className="shrink-0 text-text-icon-muted" />
      </button>
      {open ? (
        <AnchoredPopover
          anchorRef={wrapRef}
          width={288}
          maxHeight={520}
          role="dialog"
          label="Projects"
          onDismiss={() => setOpen(false)}
        >
          <input
            autoFocus
            type="text"
            aria-label="Filter projects"
            placeholder="Filter projects"
            value={filter}
            onChange={(e) => {
              setFilter(e.target.value);
              setActive(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown") {
                e.preventDefault();
                setActive((i) => Math.min(i + 1, options.length - 1));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setActive((i) => Math.max(i - 1, 0));
              } else if (e.key === "Enter") {
                e.preventDefault();
                const o = options[active];
                if (o) choose(o.path);
              } else if (e.key === "Escape") {
                e.preventDefault();
                e.stopPropagation();
                setOpen(false);
              }
            }}
            className="mb-1 h-8 w-full rounded-md bg-[var(--surface-input)] px-2 text-[12px] text-[var(--text-secondary)] outline-none"
          />
          <ul id={listId} role="listbox" aria-label="Projects" className="max-h-60 overflow-y-auto">
            {options.map((o, i) => (
              <li
                key={o.key}
                role="option"
                aria-selected={o.path === projectPath}
                onMouseEnter={() => setActive(i)}
                onContextMenu={(e) => {
                  if (!o.path) return;
                  e.preventDefault();
                  openMenu(o.path);
                }}
                onMouseDown={(e) => {
                  e.preventDefault();
                  choose(o.path);
                }}
                className={`group/row flex cursor-pointer items-baseline gap-2 rounded-md px-2 py-1.5 text-[13px] ${
                  i === active ? "bg-[var(--item-hover-bg)]" : ""
                }`}
              >
                <ProjectRowLabel
                  icon={
                    o.path ? (
                      <ProjectPathIcon path={o.path} />
                    ) : (
                      <Ico icon={Folder01Icon} size={14} className="text-text-icon-muted" />
                    )
                  }
                  name={o.text}
                  detail={o.detail}
                />
                {o.path ? (
                  <button
                    type="button"
                    tabIndex={-1}
                    aria-label={`Actions for ${o.text}`}
                    aria-haspopup="menu"
                    title="Project actions"
                    onMouseDown={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      openMenu(o.path!);
                    }}
                    className="shrink-0 self-center rounded px-1 text-[12px] text-[var(--text-muted)] opacity-0 hover:bg-[var(--item-hover-bg)] group-hover/row:opacity-100"
                  >
                    …
                  </button>
                ) : null}
              </li>
            ))}
            {options.length === 0 ? (
              <li className="px-2 py-1.5 text-[12px] text-[var(--text-muted)]">
                No matching project
              </li>
            ) : null}
          </ul>
          <div className="mt-1 border-t border-[var(--line-subtle)] pt-1">
            {projectPath ? (
              <button
                type="button"
                onClick={() => {
                  openProjectDetail(projectPath);
                  setOpen(false);
                }}
                className="w-full rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--item-hover-bg)]"
              >
                Project home
              </button>
            ) : null}
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                openProjectsList();
              }}
              className="w-full rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--item-hover-bg)]"
            >
              Show all projects
            </button>
            <button
              type="button"
              onClick={() => {
                setOpen(false);
                openNewProjectDialog();
              }}
              className="w-full rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--item-hover-bg)]"
            >
              New project
            </button>
          </div>
        </AnchoredPopover>
      ) : null}
      {menuFor ? (
        <ProjectActionsMenu
          projectPath={menuFor}
          place="switcher"
          anchorRef={wrapRef}
          label={`Actions for ${projects.find((p) => p.path === menuFor)?.name ?? menuFor}`}
          onChangeIcon={() => setPickerFor(menuFor)}
          onClose={() => setMenuFor(null)}
        />
      ) : null}
      {pickerFor ? (
        <ProjectIconPopover
          projectPath={pickerFor}
          anchorRef={wrapRef}
          onClose={() => setPickerFor(null)}
        />
      ) : null}
    </div>
  );
}
