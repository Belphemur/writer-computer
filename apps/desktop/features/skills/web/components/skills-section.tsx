// Settings > Agent > Skills (ADR 2026-12-02, the agreed mockup): one list of every skill a chat can
// see, grouped by where it lives, with a switch per skill and the problems the validator found. The
// rules are Rust's; this page shows them. Terse on purpose: names, switches, one line per problem.
import { MODE_WORDS } from "@/lib/secret-copy";
import {
  Delete02Icon,
  File01Icon,
  FolderOpenIcon,
  FolderTransferIcon,
  MoreHorizontalIcon,
} from "@hugeicons/core-free-icons";
import { useCallback, useEffect, useRef, useState } from "react";
import { BooleanControl } from "@/components/settings-panel/setting-control";
import { SettingRows, type SettingAction } from "@/components/settings-panel/setting-rows";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { useBooleanSetting } from "@/hooks/use-settings";
import { RowMenu, type RowMenuItem } from "@/components/row-menu";
import { openPath } from "@/lib/link-activation";
import { FEATURE_SETTINGS, SETTINGS_SCHEMA, type SettingDef } from "@/lib/settings-schema";
import { absoluteInVault } from "@/lib/paths";
import { confirmAction } from "@/lib/tauri";
import { logger } from "@/lib/logger";
import { useWorkspaceStore } from "@/stores/workspace-store";
import { HugeiconsIcon } from "@hugeicons/react";
import {
  skillsAllowanceRevoke,
  skillsAllowances,
  skillsClaudeFolderApply,
  skillsClaudeFolderPlan,
  skillsDelete,
  skillsInventory,
  skillsMoveToAgents,
  skillsRemoveClaudeCopy,
  skillsReveal,
  skillsSetEnabled,
  type Allowance,
  type ClaudeFolderPending,
  type Inventory,
  type SkillRow,
} from "../ipc";
import { askAgent, canAskAgent } from "../lib/ask-agent";
import { byHand, fixable, fixMessage } from "../lib/fix-skills";
import {
  badges,
  canMove,
  deleteNote,
  groups,
  hasAny,
  issues,
  switchState,
  type Issue,
  type Scope,
} from "../lib/rows";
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
  const [confirming, setConfirming] = useState<string | null>(null);
  const anchor = useRef<HTMLButtonElement>(null);
  const s = row.skill;
  const outside = s.scope === "global" || s.scope === "writer";
  // the one wrapper of a row action: a failure is logged and shown on the page, never left as an
  // unhandled rejection; `refresh` reloads the list after one that changed something
  const attempt =
    (what: () => Promise<unknown> | void, opts: { refresh?: boolean } = {}) =>
    () =>
      void Promise.resolve()
        .then(what)
        .then(() => {
          if (opts.refresh) onChanged();
        })
        .catch((e) => {
          logger.warn("skills", `a row action failed: ${String(e)}`);
          onError(String(e));
        });
  const items: RowMenuItem[] = [
    {
      id: "open",
      label: "Open SKILL.md",
      icon: File01Icon,
      // a vault skill opens beside Settings (never over it: one that cannot be opened must not
      // replace the page); a global or Writer one is outside the window, so it is shown in the
      // file manager, found by Rust in its own listing
      onSelect: attempt(() => {
        if (outside) return skillsReveal(s.scope, s.dir, true);
        if (!root) throw new Error("No vault is open.");
        return openPath(absoluteInVault(s.path, root), "new-tab-active");
      }),
    },
    {
      id: "reveal",
      label: "Reveal",
      icon: FolderOpenIcon,
      onSelect: attempt(() => skillsReveal(s.scope, s.dir, false)),
    },
  ];
  if (canMove(row)) {
    items.push({
      id: "move",
      label: "Move to .agents",
      icon: FolderTransferIcon,
      onSelect: attempt(() => skillsMoveToAgents(s.dir), { refresh: true }),
    });
  }
  if (!outside) {
    items.push({
      id: "delete",
      label: "Delete to trash",
      icon: Delete02Icon,
      destructive: true,
      // a link, a linked folder or a `.claude` twin: say what goes to the trash first
      onSelect: () => {
        const note = deleteNote(row);
        if (note) setConfirming(note);
        else attempt(() => skillsDelete(s.dir), { refresh: true })();
      },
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
      {confirming && (
        <ConfirmDialog
          title={`Delete ${s.name}?`}
          confirmLabel="Move to trash"
          destructive
          onConfirm={() => skillsDelete(s.dir).then(onChanged)}
          onClose={() => setConfirming(null)}
        >
          {confirming}
        </ConfirmDialog>
      )}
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
  const [removing, setRemoving] = useState(false);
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
        )}
        {!writer && <RowActions row={row} root={root} onChanged={onChanged} onError={onError} />}
      </div>
      {lines.map((i) => (
        <div
          key={i.text}
          data-skill-issue={i.tone}
          className={`mt-1.5 text-[12px] ${TONE[i.tone]}`}
        >
          {i.text}{" "}
          {i.action === "remove-claude" && (
            <button type="button" className="underline" onClick={() => setRemoving(true)}>
              Remove the .claude copy
            </button>
          )}
          {i.action === "ask-script" && canAskAgent() && (
            <button
              type="button"
              className="underline"
              onClick={() => {
                const request = fixMessage([row]);
                if (request) askAgent(request, null).catch((e) => onError(String(e)));
              }}
            >
              Ask the agent to add one
            </button>
          )}
        </div>
      ))}
      {removing && s.alsoInClaude && (
        <ConfirmDialog
          title="Remove the .claude copy?"
          confirmLabel="Move to trash"
          destructive
          onConfirm={() => skillsRemoveClaudeCopy(s.dir).then(onChanged)}
          onClose={() => setRemoving(false)}
        >
          {s.alsoInClaude.relation === "differs"
            ? `${s.alsoInClaude.dir} differs from ${s.dir}: its changes are lost. It goes to the trash.`
            : `${s.alsoInClaude.dir} has the same files as ${s.dir}. It goes to the trash.`}
        </ConfirmDialog>
      )}
    </div>
  );
}

const ALLOWED_PILL =
  "ml-1.5 rounded-full bg-[var(--surface-subtle)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)]";

/** The skills allowed to run their scripts without a card (an approval remembered): the skill and its
 *  project, with Revoke. One whose folder is gone shows Missing: it is still allowed in the
 *  keychain until revoked. Nothing is shown while there are none. */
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
              {r.missing && <span className="text-[var(--danger)]"> Missing</span>}
              {!r.missing && r.changed && (
                <span className="text-[var(--text-muted)]"> Changed: asks on next run</span>
              )}
              {r.secrets.map((n) => (
                <span key={n} data-skill-allowance-secret className={ALLOWED_PILL}>
                  {n}
                </span>
              ))}
              {r.folders.map((f) => (
                <span key={f.folder + f.mode} data-skill-allowance-folder className={ALLOWED_PILL}>
                  {f.folder}
                  {f.mode === "readWrite" && ` (${MODE_WORDS.readWrite})`}
                </span>
              ))}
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

const CLAUDE_FOLDER_KEY = "workspace.claude-skills-folder";

/** "a links" / "a, b link": the verb agrees with how many folders are named. */
function linkSentence(labels: readonly string[]): string {
  return `${labels.join(", ")} ${labels.length === 1 ? "links" : "link"} to .agents/skills.`;
}

/** Asks before a `.claude/skills` link to `.agents/skills` is replaced; the labels it agreed to. */
async function confirmReplace(labels: readonly string[]): Promise<string[] | null> {
  if (labels.length === 0) return [];
  const yes = await confirmAction(
    `${linkSentence(labels)} Writer replaces ${labels.length === 1 ? "that link" : "those links"} with links to the skills that are on. No skill is deleted.`,
    "Replace .claude/skills",
  );
  return yes ? [...labels] : null;
}

/** "Make vault skills available to Claude Code outside Writer": the generic row, with the steps the
 *  setting needs around its write. Turning it on asks first when a `.claude/skills` link to
 *  `.agents/skills` would be replaced (nothing is lost: the link goes, the skills stay); every
 *  way the folders are then brought to the setting, in every open vault. Under it, one line says
 *  what is waiting or was left. */
function ClaudeFolderRow({ onError }: { onError: (m: string) => void }) {
  const def = SETTINGS_SCHEMA.find((d) => d.key === CLAUDE_FOLDER_KEY);
  const on = useBooleanSetting(CLAUDE_FOLDER_KEY, false);
  const [status, setStatus] = useState<ClaudeFolderPending | null>(null);
  const load = useCallback(() => {
    skillsClaudeFolderPlan()
      .then(setStatus)
      .catch(() => setStatus(null));
  }, []);
  useEffect(load, [load, on]);
  if (!def) return null;
  const apply = async (confirmed: string[]) => {
    setStatus(await skillsClaudeFolderApply(confirmed));
  };
  const around = async (
    _def: SettingDef,
    action: SettingAction,
    run: () => Promise<void> | void,
  ) => {
    try {
      let confirmed: string[] = [];
      if (!action.reset && action.value === true) {
        const asked = await confirmReplace((await skillsClaudeFolderPlan()).replace);
        if (asked === null) return;
        confirmed = asked;
      }
      await run();
      await apply(confirmed);
    } catch (e) {
      logger.warn("skills", `the Claude Code folder could not be updated: ${String(e)}`);
      onError(String(e));
    }
  };
  const parts: string[] = [];
  if (status && on) {
    if (status.refused.length > 0) parts.push(`Left as it is: ${status.refused.join(", ")}.`);
    if (status.skipped > 0) {
      parts.push(
        `${status.skipped} skill${status.skipped === 1 ? "" : "s"} not linked: something else is there.`,
      );
    }
  }
  const replace = status && on ? status.replace : [];
  return (
    <div data-skills-claude-folder className="space-y-1.5">
      <SettingRows defs={[def]} around={around} />
      {(parts.length > 0 || replace.length > 0) && (
        <p data-skills-claude-folder-status className="px-1 text-[12px] text-[var(--text-muted)]">
          {parts.join(" ")}
          {replace.length > 0 && `${parts.length > 0 ? " " : ""}${linkSentence(replace)} `}
          {replace.length > 0 && (
            <button
              type="button"
              className="underline"
              onClick={() =>
                void confirmReplace(replace)
                  .then((asked) => (asked ? apply(asked) : undefined))
                  .catch((e) => onError(String(e)))
              }
            >
              Replace
            </button>
          )}
        </p>
      )}
    </div>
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
        logger.warn("skills", `the list could not be read: ${String(e)}`);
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
  const toFix = inv ? fixable(inv.rows).length : 0;
  const byHandCount = inv ? byHand(inv.rows).length : 0;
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
        <div className="flex items-center gap-2">
          {inv && toFix > 0 && canAskAgent() && (
            <button
              type="button"
              data-fix-skills
              onClick={() => {
                const request = fixMessage(inv.rows);
                if (request) askAgent(request, null).catch((e) => setError(String(e)));
              }}
              className="h-8 rounded-lg bg-[var(--surface-subtle)] px-3 text-[13px] text-[var(--text-primary)] hover:bg-[var(--item-hover-bg)]"
            >
              {`Fix ${toFix} ${toFix === 1 ? "skill" : "skills"}`}
            </button>
          )}
          <button
            type="button"
            onClick={() => setView("new")}
            className="h-8 rounded-lg bg-[var(--link-color)] px-3 text-[13px] text-white"
          >
            New skill
          </button>
        </div>
      </div>

      <p data-skills-scope-line className="px-1 text-[12px] text-[var(--text-muted)]">
        Switches apply to agents Writer starts; with Claude Code outside Writer on, also to Claude
        Code in a terminal.
      </p>

      {byHandCount > 0 && (
        <p data-skills-by-hand className="px-1 text-[12px] text-[var(--text-muted)]">
          {`${byHandCount} ${byHandCount === 1 ? "skill" : "skills"} can't be fixed by the agent: reached through a link or in .claude.`}
        </p>
      )}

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
      <ClaudeFolderRow onError={setError} />
    </div>
  );
}
