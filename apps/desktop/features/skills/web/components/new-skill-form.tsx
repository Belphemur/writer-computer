// The New skill form (ADR 2026-12-02, mockup step 2): the same rules the agent's tool uses, checked
// as you type by the one validator (Rust, through `skillsCheck`). Create writes the files, turns
// the skill on and opens SKILL.md. The form never holds a secret's value: "Save…" opens the
// secret-entry window, where it is typed and stored; "The agent never sees these values".
import { useEffect, useMemo, useState } from "react";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { FolderGrants, useFolderModes } from "@/components/folder-grants";
import { openPath } from "@/lib/link-activation";
import { absoluteInVault } from "@/lib/paths";
import { logger } from "@/lib/logger";
import { secretErrorText } from "@/lib/secrets-client";
import { onSecretEntryDone } from "@/stores/secrets-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import {
  skillsCheck,
  skillsCreate,
  skillsFormFolders,
  skillsFormSecretEntry,
  skillsSecretNames,
  type CheckDraft,
  type Checked,
  type Finding,
  type Folder,
} from "../ipc";
import { askAgent, askAgentPrompt, canAskAgent } from "../lib/ask-agent";
import { hasError } from "../lib/rows";

const INPUT =
  "h-9 w-full rounded-lg border border-transparent bg-[var(--surface-input)] px-3 text-[13px] text-[var(--text-secondary)] font-[inherit] outline-none focus:border-[var(--focus-border)]";
const LABEL = "mb-1 block text-[12.5px] font-medium text-[var(--text-primary)]";
const BTN =
  "h-8 rounded-lg px-3 text-[13px] text-[var(--text-secondary)] hover:bg-[var(--item-hover-bg)]";

const STARTER = `## When to use

## Steps
1. If the target is not named, ask the user.
2. Run \`scripts/run.py --dry-run\` and show the plan.
3. After the user agrees, run it again without \`--dry-run\`.`;

/** Length in characters (code points), the unit the validator counts in. */
const chars = (text: string): number => [...text].length;

interface SecretRow {
  name: string;
}

export function NewSkillForm({
  projects,
  onDone,
}: {
  projects: readonly string[];
  onDone: () => void;
}) {
  const root = useWorkspaceStore((s) => s.root);
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [place, setPlace] = useState("vault");
  const [instructions, setInstructions] = useState(STARTER);
  const [scripts, setScripts] = useState(true);
  const [references, setReferences] = useState(false);
  const [assets, setAssets] = useState(false);
  const [secrets, setSecrets] = useState<SecretRow[]>([]);
  // the folders of the home folder the script reads: one line each, resolved for the picker
  const [folderText, setFolderText] = useState("");
  const [folderRows, setFolderRows] = useState<Folder[]>([]);
  const [folderError, setFolderError] = useState<string | null>(null);
  const modes = useFolderModes(folderRows);
  const folderLines = useMemo(
    () =>
      folderText
        .split("\n")
        .map((l) => l.trim())
        .filter((l) => l !== ""),
    [folderText],
  );
  const folderKey = JSON.stringify(folderLines);
  const [stored, setStored] = useState<ReadonlySet<string>>(new Set());
  const [findings, setFindings] = useState<Finding[]>([]);
  // the validator's own limits, from its answer (a count in characters, never UTF-16 units)
  const [limits, setLimits] = useState<Checked["limits"] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refreshStored = () =>
    skillsSecretNames()
      .then((n) => setStored(new Set(n)))
      .catch(() => setStored(new Set()));
  useEffect(() => {
    void refreshStored();
    // the entry window stored a value: the row says "Already stored"
    let off: (() => void) | null = null;
    let gone = false;
    onSecretEntryDone(() => void refreshStored()).then(
      (un) => (gone ? un() : (off = un)),
      () => {},
    );
    return () => {
      gone = true;
      off?.();
    };
  }, []);

  // What the check and Create are given: the form with its secrets as names. A value is never in
  // it: it is typed in the entry window.
  const checkDraft: CheckDraft = {
    name,
    description,
    place,
    instructions,
    scripts,
    references,
    assets,
    secrets: secrets.map((s) => s.name.trim()).filter((n) => n !== ""),
    folders: folderLines,
    // Read-only unless the user left a line that asked to write on Read and write
    readOnly: modes.readOnly,
  };
  const checkKey = JSON.stringify(checkDraft);

  // The one validator, asked a moment after the last keystroke; a stale answer is dropped.
  useEffect(() => {
    let live = true;
    const t = setTimeout(() => {
      skillsCheck(JSON.parse(checkKey) as CheckDraft)
        .then((c) => {
          if (!live) return;
          setFindings(c.findings);
          setLimits(c.limits);
        })
        .catch((e) => logger.warn("skills: the check failed", e));
    }, 200);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [checkKey]);

  // The lines resolved a moment after the last keystroke; a stale answer is dropped.
  useEffect(() => {
    let live = true;
    const lines = JSON.parse(folderKey) as string[];
    if (lines.length === 0) {
      setFolderRows([]);
      setFolderError(null);
      return;
    }
    const t = setTimeout(() => {
      skillsFormFolders(lines).then(
        (rows) => {
          if (!live) return;
          setFolderRows(rows);
          setFolderError(null);
        },
        (e) => {
          if (!live) return;
          setFolderRows([]);
          setFolderError(secretErrorText(e));
        },
      );
    }, 200);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [folderKey]);

  const blocked =
    hasError(findings) || folderError !== null || name === "" || description.trim() === "";
  const forName = findings.filter((f) => f.field === "name");
  const forDescription = findings.filter((f) => f.field === "description");
  const others = findings.filter((f) => f.field !== "name" && f.field !== "description");
  const missing = secrets.filter((s) => s.name.trim() !== "" && !stored.has(s.name.trim()));
  const [entryError, setEntryError] = useState<string | null>(null);
  async function saveSecret(secret: string) {
    setEntryError(null);
    try {
      await skillsFormSecretEntry(secret);
    } catch (e) {
      setEntryError(secretErrorText(e));
    }
  }

  const tree = [
    `${place === "vault" ? "" : `${place}/`}.agents/skills/${name || "name"}/`,
    "  SKILL.md",
    ...(scripts ? ["  scripts/run.py"] : []),
    ...(references ? ["  references/"] : []),
    ...(assets ? ["  assets/"] : []),
  ];

  async function create() {
    setBusy(true);
    setError(null);
    let made;
    try {
      made = await skillsCreate(checkDraft);
    } catch (e) {
      setError(String(e));
      setBusy(false);
      return;
    }
    // `made.path` is vault-relative; the new file opens beside Settings. The skill exists now, so
    // a failure to open it keeps the form (Create stays off: the name is taken) and says so.
    try {
      if (!root) throw new Error("No vault is open.");
      await openPath(absoluteInVault(made.path, root), "new-tab-active");
      onDone();
    } catch (e) {
      logger.warn("skills", `the new skill could not be opened: ${String(e)}`);
      setError(`The skill was created, but it could not be opened: ${String(e)}`);
    }
  }

  return (
    <form
      data-new-skill
      className="space-y-4"
      onSubmit={(e) => {
        e.preventDefault();
        if (!blocked && !busy) void create();
      }}
    >
      <div className="grid grid-cols-2 gap-3">
        <div>
          <label className={LABEL} htmlFor="sk-name">
            Name
          </label>
          <input
            id="sk-name"
            className={INPUT}
            value={name}
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => setName(e.target.value)}
          />
          <div
            data-skill-name-msg
            className={`mt-1 flex justify-between text-[11.5px] ${
              forName.length > 0 ? "text-[var(--danger)]" : "text-[var(--text-muted)]"
            }`}
          >
            <span>{forName[0]?.message ?? (name ? "Valid" : "Lowercase, digits and hyphens")}</span>
            <span>{limits ? `${chars(name)}/${limits.name}` : ""}</span>
          </div>
        </div>
        <div>
          <span className={LABEL}>Where</span>
          <Dropdown
            ariaLabel="Where"
            className={`${DROPDOWN_SETTINGS_CLASS} w-full max-w-none`}
            value={place}
            options={[
              ...projects.map((p) => ({ value: p, label: `Project · ${p}` })),
              { value: "vault", label: "Vault" },
            ]}
            onChange={setPlace}
          />
          <div className="mt-1 text-[11.5px] text-[var(--text-muted)]">Saved in .agents/skills</div>
        </div>
      </div>

      <div>
        <label className={LABEL} htmlFor="sk-desc">
          Description
        </label>
        <input
          id="sk-desc"
          className={INPUT}
          value={description}
          onChange={(e) => setDescription(e.target.value)}
        />
        <div
          className={`mt-1 flex justify-between text-[11.5px] ${
            forDescription.length > 0 ? "text-[var(--danger)]" : "text-[var(--text-muted)]"
          }`}
        >
          <span>{forDescription[0]?.message ?? "What it does and when to use it"}</span>
          <span>{limits ? `${chars(description)}/${limits.description}` : ""}</span>
        </div>
      </div>

      <div>
        <label className={LABEL} htmlFor="sk-body">
          Instructions
        </label>
        <textarea
          id="sk-body"
          rows={8}
          className={`${INPUT} h-auto py-2 font-mono text-[12.5px]`}
          value={instructions}
          onChange={(e) => setInstructions(e.target.value)}
        />
        <div className="mt-1 text-[11.5px] text-[var(--text-muted)]">
          The script does the work; these say when and how to run it.
        </div>
      </div>

      <fieldset>
        <legend className={LABEL}>Folders</legend>
        <div className="flex gap-4 text-[13px] text-[var(--text-secondary)]">
          <label>
            <input
              type="checkbox"
              checked={scripts}
              onChange={(e) => setScripts(e.target.checked)}
            />{" "}
            scripts (starter run.py)
          </label>
          <label>
            <input
              type="checkbox"
              checked={references}
              onChange={(e) => setReferences(e.target.checked)}
            />{" "}
            references
          </label>
          <label>
            <input type="checkbox" checked={assets} onChange={(e) => setAssets(e.target.checked)} />{" "}
            assets
          </label>
        </div>
      </fieldset>

      <div data-skill-home-folders>
        <label className={LABEL} htmlFor="sk-home">
          Home folders the script reads
        </label>
        <textarea
          id="sk-home"
          rows={2}
          className={`${INPUT} h-auto py-2 font-mono text-[12.5px]`}
          placeholder="~/.aws"
          spellCheck={false}
          value={folderText}
          onChange={(e) => setFolderText(e.target.value)}
        />
        <div
          data-skill-home-folders-msg
          className={`mt-1 text-[11.5px] ${
            folderError ? "text-[var(--danger)]" : "text-[var(--text-muted)]"
          }`}
        >
          {folderError ?? "One path per line. Read-only is usually enough."}
        </div>
        {folderRows.length > 0 && (
          <div className="mt-1.5">
            <FolderGrants folders={folderRows} modes={modes} />
          </div>
        )}
      </div>

      <div>
        <span className={LABEL}>Secrets the script needs</span>
        {secrets.map((s, i) => {
          const isStored = stored.has(s.name.trim());
          return (
            <div key={i} data-skill-secret className="mb-1.5 flex items-center gap-2">
              <input
                aria-label="Secret name"
                className={`${INPUT} w-44 font-mono uppercase`}
                placeholder="JIRA_TOKEN"
                value={s.name}
                onChange={(e) =>
                  setSecrets((all) =>
                    all.map((x, j) => (j === i ? { ...x, name: e.target.value.toUpperCase() } : x)),
                  )
                }
              />
              {isStored ? (
                <span className="flex-1 text-[12px] text-[var(--text-muted)]">
                  Already stored · granted to Agent
                </span>
              ) : (
                <span className="flex flex-1 items-center gap-2 text-[12px] text-[var(--text-muted)]">
                  Not stored yet
                  <button
                    type="button"
                    className={BTN}
                    disabled={s.name.trim() === ""}
                    aria-label={`Save ${s.name || "the secret"}`}
                    onClick={() => void saveSecret(s.name.trim())}
                  >
                    Save…
                  </button>
                </span>
              )}
              <button
                type="button"
                className={BTN}
                onClick={() => setSecrets((all) => all.filter((_, j) => j !== i))}
              >
                Remove
              </button>
            </div>
          );
        })}
        <div className="flex justify-between text-[11.5px] text-[var(--text-muted)]">
          <button
            type="button"
            className={BTN}
            onClick={() => setSecrets((all) => [...all, { name: "" }])}
          >
            + Add secret
          </button>
          <span>
            The agent never sees these values. Only Writer stores them, in your system keychain.
          </span>
        </div>
        {missing.length > 0 && (
          <p className="mt-1 text-[11.5px] text-[var(--text-muted)]">
            Not stored yet: {missing.map((m) => m.name).join(", ")}. Create now and save them later.
          </p>
        )}
        {entryError && (
          <p role="alert" className="mt-1 text-[11.5px] text-[var(--danger)]">
            {entryError}
          </p>
        )}
      </div>

      <pre
        aria-label="Files"
        className="rounded-lg bg-[var(--surface-subtle)] px-3 py-2 font-mono text-[12px] text-[var(--text-secondary)]"
      >
        {tree.join("\n")}
      </pre>

      {others.map((f) => (
        <p
          key={f.code + f.message}
          data-skill-finding={f.severity}
          className={`text-[12px] ${f.severity === "error" ? "text-[var(--danger)]" : "text-[var(--text-muted)]"}`}
        >
          {f.message}
        </p>
      ))}
      {error && (
        <p role="alert" className="text-[12.5px] text-[var(--danger)]">
          {error}
        </p>
      )}

      <div className="flex justify-end gap-2">
        <button type="button" className={BTN} onClick={onDone}>
          Cancel
        </button>
        {canAskAgent() && (
          <button
            type="button"
            className={BTN}
            onClick={() => {
              askAgent(
                askAgentPrompt({
                  name,
                  description,
                  place,
                  instructions: instructions === STARTER ? "" : instructions,
                  secrets: secrets.map((s) => s.name).filter(Boolean),
                }),
                place === "vault" ? null : place,
              ).then(onDone, (e) => setError(String(e)));
            }}
          >
            Ask the agent to write it
          </button>
        )}
        <button
          type="submit"
          disabled={blocked || busy}
          className="h-8 rounded-lg bg-[var(--link-color)] px-3 text-[13px] text-white disabled:opacity-50"
        >
          Create
        </button>
      </div>
    </form>
  );
}
