// Settings > Agent > Skills (ADR 2026-12-02, the agreed mockup): one list of every skill a chat can
// see, grouped by where it lives, with a switch per skill and the problems the validator found. The
// rules are Rust's; this page shows them. Terse on purpose: names, switches, one line per problem.
import {
  Delete02Icon,
  File01Icon,
  FolderOpenIcon,
  FolderTransferIcon,
  MoreHorizontalIcon,
} from "@hugeicons/core-free-icons";
import { useCallback, useEffect, useRef, useState } from "react";
import { BooleanControl } from "@/components/settings-panel/setting-control";
import { SettingRows } from "@/components/settings-panel/setting-rows";
import { RowMenu, type RowMenuItem } from "@/components/row-menu";
import { openPath } from "@/lib/link-activation";
import { FEATURE_SETTINGS, type SettingDef } from "@/lib/settings-schema";
import { revealInFileManager } from "@/lib/tauri";
import { logger } from "@/lib/logger";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { HugeiconsIcon } from "@hugeicons/react";
import {
  skillsAllowanceRevoke,
  skillsAllowances,
  skillsDelete,
  skillsInventory,
  skillsMoveToAgents,
  skillsSetEnabled,
  type Allowance,
  type Inventory,
  type SkillRow,
} from "../ipc";
import { askAgent, canAskAgent } from "../lib/ask-agent";
import { badges, groups, hasAny, issues, switchState, type Issue, type Scope } from "../lib/rows";
import { NewSkillForm } from "./new-skill-form";

const CARD =
  "overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]";
const TONE: Record<Issue["tone"], string> = {
  error: "text-[var(--danger)]",
  warn: "text-[var(--agent-warn)]",
  hint: "text-[var(--text-muted)]",
};
const SCOPES: { id: Scope; label: string }[] = [
  { id: "all", label: "All" },
  { id: "vault", label: "Vault" },
  { id: "global", label: "Global" },
];

function Pill({ text, accent }: { text: string; accent?: boolean }) {
  return (
    <span
      className={`rounded-full px-1.5 py-0.5 text-[11px] font-normal ${
        accent
          ? "bg-[var(--surface-subtle)] text-[var(--link-color)]"
          : "bg-[var(--surface-subtle)] text-[var(--text-muted)]"
      }`}
    >
      {text}
    </span>
  );
}

function RowActions({
  row,
  root,
  onChanged,
  onError,
}: {
  row: SkillRow;
  root: string | null;
  onChanged: () => void;
  onError: (m: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const s = row.skill;
  const outside = s.scope === "global" || s.scope === "writer";
  const run = (what: () => Promise<unknown>) => () =>
    void what()
      .then(onChanged)
      .catch((e) => onError(String(e)));
  const items: RowMenuItem[] = [
    {
      id: "open",
      label: "Open SKILL.md",
      icon: File01Icon,
      onSelect: () =>
        outside ? void revealInFileManager(s.path) : void openPath(s.path, "current"),
    },
    {
      id: "reveal",
      label: "Reveal",
      icon: FolderOpenIcon,
      onSelect: () => {
        const abs = outside ? s.dir : root ? `${root}/${s.dir}` : null;
        if (abs) void revealInFileManager(abs);
      },
    },
  ];
  if (s.native && !outside) {
    items.push({
      id: "move",
      label: "Move to .agents",
      icon: FolderTransferIcon,
      onSelect: run(() => skillsMoveToAgents(s.dir)),
    });
  }
  if (!outside) {
    items.push({
      id: "delete",
      label: "Delete to trash",
      icon: Delete02Icon,
      destructive: true,
      onSelect: run(() => skillsDelete(s.dir)),
    });
  }
  return (
    <>
      <button
        ref={anchor}
        type="button"
        aria-label={`More for ${s.name}`}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="grid h-7 w-7 place-items-center rounded-md text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)]"
      >
        <HugeiconsIcon icon={MoreHorizontalIcon} size={16} />
      </button>
      {open && (
        <RowMenu
          items={items}
          anchorRef={anchor}
          label={`Actions for ${s.name}`}
          onClose={() => setOpen(false)}
        />
      )}
    </>
  );
}

function Row({
  row,
  first,
  root,
  onChanged,
  onError,
}: {
  row: SkillRow;
  first: boolean;
  root: string | null;
  onChanged: () => void;
  onError: (m: string) => void;
}) {
  const s = row.skill;
  const writer = s.scope === "writer";
  const sw = switchState(row);
  const lines = issues(row);
  return (
    <div
      data-skill={s.name}
      data-skill-scope={s.scope}
      className={`px-4 py-3 text-[13px] ${first ? "" : "border-t border-[var(--line-subtler)]"} ${
        !sw.on && !writer ? "opacity-70" : ""
      }`}
    >
      <div className="flex items-center gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5 font-medium text-[var(--text-primary)]">
            <span className="font-mono">{s.name}</span>
            {badges(row).map((b) => (
              <Pill key={b.text} {...b} />
            ))}
          </div>
          {s.description && (
            <div className="mt-0.5 truncate text-[var(--text-muted)]" title={s.description}>
              {s.description}
            </div>
          )}
        </div>
        {writer ? (
          <span className="shrink-0 text-[12px] text-[var(--text-muted)]">Follows its feature</span>
        ) : (
          <>
            <BooleanControl
              value={sw.on}
              disabled={sw.disabled}
              label={s.name}
              onChange={(on) =>
                void skillsSetEnabled(s.scope, s.dir, s.name, on)
                  .then(onChanged)
                  .catch((e) => onError(String(e)))
              }
            />
            <RowActions row={row} root={root} onChanged={onChanged} onError={onError} />
          </>
        )}
      </div>
      {lines.map((i) => (
        <div
          key={i.text}
          data-skill-issue={i.tone}
          className={`mt-1.5 text-[12px] ${TONE[i.tone]}`}
        >
          {i.text}{" "}
          {i.action === "move" && (
            <button
              type="button"
              className="underline"
              onClick={() =>
                void skillsMoveToAgents(s.dir)
                  .then(onChanged)
                  .catch((e) => onError(String(e)))
              }
            >
              Move to .agents
            </button>
          )}
          {i.action === "ask-script" && canAskAgent() && (
            <button
              type="button"
              className="underline"
              onClick={() =>
                void askAgent(
                  `Add a script to the skill ${s.name} so it gives the same result every time. Test it, then update the skill.`,
                  s.project,
                )
              }
            >
              Ask the agent to add one
            </button>
          )}
        </div>
      ))}
    </div>
  );
}

/** The skills allowed to run their scripts without a card ("Always allow"): the skill and its
 *  project, with Revoke. Nothing is shown while there are none. */
function AllowedToRun() {
  const [rows, setRows] = useState<Allowance[]>([]);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => {
    skillsAllowances()
      .then(setRows)
      .catch(() => setRows([]));
  }, []);
  useEffect(load, [load]);
  if (rows.length === 0 && !error) return null;
  return (
    <section aria-label="Allowed to run" data-skills-allowances>
      <h3 className="px-1 pb-2 pt-1 text-[13px] font-medium text-[var(--text-primary)]">
        Allowed to run
      </h3>
      <div className={CARD}>
        {rows.map((r, i) => (
          <div
            key={r.key}
            data-skill-allowance
            className={`flex items-center justify-between gap-3 px-3 py-2 text-[13px] ${
              i > 0 ? "border-t border-[var(--line-subtle)]" : ""
            }`}
          >
            <span>
              <span className="font-mono">{r.skill}</span>{" "}
              <span className="text-[var(--text-muted)]">
                {r.project === "" ? "in the vault" : `in ${r.project}`}
              </span>
            </span>
            <button
              type="button"
              className="text-[var(--danger)] underline"
              onClick={() =>
                void skillsAllowanceRevoke(r.key)
                  .then(load)
                  .catch((e) => setError(String(e)))
              }
            >
              Revoke
            </button>
          </div>
        ))}
      </div>
      {error && (
        <p role="alert" className="px-1 pt-1 text-[12.5px] text-[var(--danger)]">
          {error}
        </p>
      )}
    </section>
  );
}

export function SkillsSection() {
  const [inv, setInv] = useState<Inventory | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [scope, setScope] = useState<Scope>("all");
  const [query, setQuery] = useState("");
  const [view, setView] = useState<"list" | "new">("list");
  const root = useWorkspaceStore((s) => s.root);
  const defs = ((FEATURE_SETTINGS.skills ?? []) as readonly SettingDef[]).slice();

  const load = useCallback(() => {
    skillsInventory()
      .then((i) => {
        setInv(i);
        setError(null);
      })
      .catch((e) => {
        logger.warn("skills: the list could not be read", e);
        setError(String(e));
      });
  }, []);
  useEffect(load, [load]);

  if (view === "new") {
    return (
      <NewSkillForm
        projects={inv?.projects ?? []}
        onDone={() => {
          setView("list");
          load();
        }}
      />
    );
  }
  const shown = inv ? groups(inv, scope, query) : [];
  return (
    <div className="space-y-4" data-skills-section>
      <div className="flex items-center justify-between gap-3">
        <div className="flex gap-1" role="group" aria-label="Scope">
          {SCOPES.map((s) => (
            <button
              key={s.id}
              type="button"
              aria-pressed={scope === s.id}
              onClick={() => setScope(s.id)}
              className={`rounded-md px-2.5 py-1 text-[12.5px] ${
                scope === s.id
                  ? "bg-[var(--surface-subtle)] text-[var(--text-primary)]"
                  : "text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)]"
              }`}
            >
              {s.label}
            </button>
          ))}
        </div>
        <input
          aria-label="Search skills"
          placeholder="Search skills"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className="h-8 w-56 rounded-lg border border-transparent bg-[var(--surface-input)] px-3 text-[13px] text-[var(--text-secondary)] outline-none focus:border-[var(--focus-border)]"
        />
        <button
          type="button"
          onClick={() => setView("new")}
          className="h-8 rounded-lg bg-[var(--link-color)] px-3 text-[13px] text-white"
        >
          New skill
        </button>
      </div>

      {error && (
        <p role="alert" className="text-[12.5px] text-[var(--danger)]">
          {error}
        </p>
      )}
      {inv && !hasAny(inv) && !query && (
        <p className="text-[13px] text-[var(--text-muted)]">No skills yet.</p>
      )}
      {shown.map((g) => (
        <section key={g.id} aria-label={g.title} data-skills-group={g.id}>
          <h3 className="flex justify-between px-1 pb-2 pt-1 text-[13px] font-medium text-[var(--text-primary)]">
            <span>{g.title}</span>
            <span className="font-mono text-[11.5px] font-normal text-[var(--text-muted)]">
              {g.where}
            </span>
          </h3>
          <div className={CARD}>
            {g.rows.map((r, i) => (
              <Row
                key={`${r.skill.scope}:${r.skill.dir}`}
                row={r}
                first={i === 0}
                root={root}
                onChanged={load}
                onError={setError}
              />
            ))}
          </div>
        </section>
      ))}
      <AllowedToRun />
      <p className="px-1 text-[12px] text-[var(--text-muted)]">
        Changes apply to the next chat; an open chat keeps the skills it started with.
      </p>
      {defs.length > 0 && <SettingRows defs={defs} />}
    </div>
  );
}
