// The New skill form (ADR 2026-12-02, mockup step 2): the same rules the agent's tool uses, checked
// as you type by the one validator (Rust, through `skillsCheck`). Create writes the files, stores
// the typed secrets, turns the skill on and opens SKILL.md. A secret's value goes to Create and to
// nothing else; "The agent never sees these values".
import { useEffect, useMemo, useState } from "react";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";
import { openPath } from "@/lib/link-activation";
import { logger } from "@/lib/logger";
import {
  skillsCheck,
  skillsCreate,
  skillsSecretNames,
  type CheckDraft,
  type Checked,
  type Finding,
  type FormDraft,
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
  value: string;
}

export function NewSkillForm({
  projects,
  onDone,
}: {
  projects: readonly string[];
  onDone: () => void;
}) {
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [place, setPlace] = useState("vault");
  const [instructions, setInstructions] = useState(STARTER);
  const [scripts, setScripts] = useState(true);
  const [references, setReferences] = useState(false);
  const [assets, setAssets] = useState(false);
  const [secrets, setSecrets] = useState<SecretRow[]>([]);
  const [stored, setStored] = useState<ReadonlySet<string>>(new Set());
  const [findings, setFindings] = useState<Finding[]>([]);
  // the validator's own limits, from its answer (a count in characters, never UTF-16 units)
  const [limits, setLimits] = useState<Checked["limits"] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    skillsSecretNames()
      .then((n) => setStored(new Set(n)))
      .catch(() => setStored(new Set()));
  }, []);

  const draft = useMemo<FormDraft>(
    () => ({
      name,
      description,
      place,
      instructions,
      scripts,
      references,
      assets,
      secrets: secrets
        .filter((s) => s.name.trim() !== "")
        .map((s) => ({
          name: s.name.trim(),
          value: stored.has(s.name.trim()) || s.value === "" ? null : s.value,
        })),
    }),
    [name, description, place, instructions, scripts, references, assets, secrets, stored],
  );

  // What the live check is given: the form without its values (names only), so typing a value
  // neither sends it nor asks again.
  const checkDraft = useMemo<CheckDraft>(
    () => ({
      name,
      description,
      place,
      instructions,
      scripts,
      references,
      assets,
      secrets: secrets.map((s) => s.name.trim()).filter((n) => n !== ""),
    }),
    [name, description, place, instructions, scripts, references, assets, secrets],
  );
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

  const blocked = hasError(findings) || name === "" || description.trim() === "";
  const forName = findings.filter((f) => f.field === "name");
  const forDescription = findings.filter((f) => f.field === "description");
  const others = findings.filter((f) => f.field !== "name" && f.field !== "description");
  const missing = secrets.filter(
    (s) => s.name.trim() !== "" && !stored.has(s.name.trim()) && s.value === "",
  );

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
    try {
      const made = await skillsCreate(draft);
      void openPath(made.path, "current");
      onDone();
    } catch (e) {
      setError(String(e));
      setBusy(false);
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
                <input
                  type="password"
                  aria-label={`Value of ${s.name || "the secret"}`}
                  autoComplete="off"
                  className={`${INPUT} flex-1`}
                  placeholder="Not stored yet: paste the value"
                  value={s.value}
                  onChange={(e) =>
                    setSecrets((all) =>
                      all.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)),
                    )
                  }
                />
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
            onClick={() => setSecrets((all) => [...all, { name: "", value: "" }])}
          >
            + Add secret
          </button>
          <span>
            The agent never sees these values. Only Writer stores them, in your system keychain.
          </span>
        </div>
        {missing.length > 0 && (
          <p className="mt-1 text-[11.5px] text-[var(--text-muted)]">
            Not stored yet: {missing.map((m) => m.name).join(", ")}. Create without a value and add
            it in Settings &gt; Secrets.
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
              void askAgent(
                askAgentPrompt({
                  name,
                  description,
                  place,
                  instructions: instructions === STARTER ? "" : instructions,
                  secrets: secrets.map((s) => s.name).filter(Boolean),
                }),
                place === "vault" ? null : place,
              );
              onDone();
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
