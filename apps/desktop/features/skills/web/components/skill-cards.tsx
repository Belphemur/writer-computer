// The cards under the agent's skill tool calls (ADR 2026-12-02 point 8 and the Addendum), mounted by
// the agent pane through the `agentToolCards` point: the review of a write or a run the app is
// waiting on, and "Skill created". The review shows everything the call would write or run, in
// full, read from the app (`skillsReviewGet`); Approve sends the user's answer back and the
// agent's retried call goes through. The facts come from the structured outcome the tool's result
// ends with (`lib/outcome.ts`), never from its prose. The card has no field for a value: "Save…"
// on a secret the card names opens the secret-entry window for this chat's project
// (`skillsOpenSecretEntry`, counted against the chat's limits), and "The agent never sees these
// values".
import { useEffect, useRef, useState } from "react";
import { hasHidden } from "@/lib/visible-chars";
import { formatBytes } from "@/lib/byte-size";
import { openPath } from "@/lib/link-activation";
import { absoluteInVault } from "@/lib/paths";
import { logger } from "@/lib/logger";
import { AgentWaiting } from "@/components/agent-waiting";
import { CodeText } from "@/components/diff/code-text";
import { TextDiffView } from "@/components/diff/text-diff-view";
import { SecretRow } from "@/components/secret-row";
import { SplitButton } from "@/components/split-button";
import { FolderGrants, useFolderModes } from "@/components/folder-grants";
import { secretErrorText } from "@/lib/secrets-client";
import { onSecretEntryDone } from "@/stores/secrets-store";
import { useWorkspaceStore } from "@/stores/workspace-store";
import type { ToolCardProps } from "@/lib/features/agent-tool-cards";
import {
  skillsDelete,
  skillsOpenSecretEntry,
  skillsReviewAnswer,
  skillsReviewGet,
  skillsSecretNames,
  skillsSetEnabled,
  type CardReason,
  type Preview,
} from "../ipc";
import { parseOutcome, scopeOf, type Outcome } from "../lib/outcome";
import { CHAT_NOTE, DATA_WRITES_LINE, PROJECT_NOTE } from "../lib/allow-notes";
import { NOT_KEPT, isReviewGone, isReviewNotKept } from "../lib/review-errors";

const NO_FOLDERS: Preview["folders"] = [];

const APPROVE = "rounded-md bg-[var(--surface-subtle)] px-2.5 py-1 font-medium";
// the split half-buttons join into one control by their borders
const APPROVE_SPLIT = `${APPROVE} border border-[var(--line-subtle)]`;

const PRE =
  "max-h-56 overflow-auto rounded-md bg-[var(--surface-subtle)] px-2 py-1.5 font-mono text-[11.5px] whitespace-pre-wrap break-words";

const TITLE: Record<string, string> = {
  create: "Create skill",
  update: "Update skill",
  run: "Run skill script",
};

const noop = () => {};

/** What an approval is remembered for: this run only, the skill's current files in this project
 *  (the keychain, behind the native dialog), or this chat (held in memory). */
type RememberScope = "once" | "project" | "chat";

/** What the card shows of its files: an update, each changed file as a diff against the disk and
 *  the unchanged ones by name; anything else (a create, a run, a changed file too large to diff)
 *  the file's text as it is. The same colouring either way (`lib/code-highlight.ts`). A run's data
 *  files (outside `SKILL.md` and `scripts/`) are listed by path and size, collapsed, never their
 *  text, with one line when the run may change its `references/` and `assets/`; what the vault
 *  view hides and code outside `scripts/` are named as left out (ADR 2026-12-12 addendum
 *  2026-12-15). An update a script made says so first, its source behind a disclosure (ADR
 *  2026-12-16). What is approved is the planned text of every file
 *  (`files[].text`, the digest's), never these views. */
function ReviewFiles({ preview }: { preview: Preview }) {
  const update = preview.kind === "update";
  // "Keep these changes?": the run's data changes are the card, so their list starts open
  const keep = preview.kind === "keep";
  const data = preview.files.filter((f) => f.change === "data");
  const leftOut = preview.files.filter((f) => f.change === "leftOut");
  const shown = preview.files.filter(
    (f) => !(update && f.change === "unchanged") && f.change !== "data" && f.change !== "leftOut",
  );
  const hidden = shown.filter((f) => hasHidden(f.text));
  const same = preview.files.filter((f) => update && f.change === "unchanged");
  return (
    <>
      {preview.script != null && (
        <details data-review-script className="[&>summary]:cursor-pointer">
          <summary className="text-[11.5px] text-[var(--text-muted)]">Made by a script</summary>
          <div className="mt-1">
            <CodeText text={preview.script} fileName="script.py" label="Script" />
          </div>
        </details>
      )}
      {shown.map((f) => (
        <div key={f.path} data-review-file={f.change}>
          <div className="mb-0.5 flex items-center gap-1.5 font-mono text-[11.5px] text-[var(--text-muted)]">
            {f.path}
            {update && (
              <span className="rounded-full bg-[var(--surface-subtle)] px-1.5 text-[10.5px] leading-4">
                {f.change === "new" ? "New" : "Changed"}
                {f.note && ` · ${f.note}`}
              </span>
            )}
          </div>
          {update && f.diff ? (
            <TextDiffView
              diff={f.diff}
              fileName={f.path}
              label={`Changes to ${f.path}`}
              className="max-h-56"
            />
          ) : (
            <CodeText text={f.text} fileName={f.path} label={f.path} />
          )}
        </div>
      ))}
      {hidden.length > 0 && (
        <p data-review-hidden className="text-[11.5px] text-[var(--danger)]">
          Hidden characters:{" "}
          <span className="font-mono">{hidden.map((f) => f.path).join(", ")}</span>
        </p>
      )}
      {same.length > 0 && (
        <p data-review-unchanged className="text-[11.5px] text-[var(--text-muted)]">
          Unchanged: <span className="font-mono">{same.map((f) => f.path).join(", ")}</span>
        </p>
      )}
      {data.length > 0 && (
        <details data-review-data open={keep} className="[&>summary]:cursor-pointer">
          <summary className="text-[11.5px] text-[var(--text-muted)]">
            Data files ({data.length})
          </summary>
          <ul className="mt-1 space-y-0.5 text-[11.5px]">
            {data.map((f) => (
              <li key={f.path} className="flex items-baseline gap-1.5">
                <span className="font-mono break-all">{f.path}</span>
                <span className="shrink-0 text-[var(--text-muted)]">
                  {f.note && `${f.note} · `}
                  {formatBytes(f.size ?? 0)}
                </span>
              </li>
            ))}
          </ul>
        </details>
      )}
      {preview.writesData && (
        <p data-review-data-writable className="text-[11.5px] text-[var(--text-muted)]">
          {DATA_WRITES_LINE}
        </p>
      )}
      {leftOut.length > 0 && (
        <p data-review-left-out className="text-[11.5px] text-[var(--text-muted)]">
          Left out: <span className="font-mono">{leftOut.map((f) => f.path).join(", ")}</span>
        </p>
      )}
    </>
  );
}

/** Seconds as the card says them: whole minutes as minutes. */
function duration(secs: number): string {
  return secs >= 60 && secs % 60 === 0 ? `${secs / 60} min` : `${secs} s`;
}

/**
 * A skill's run time (`metadata.writer-timeout`) as its card says it, with the time before it
 * when an update changes it.
 */
export function runTimeLabel(secs: number, was?: number | null): string {
  const now = `Runs up to ${duration(secs)}`;
  return was == null ? now : `${now}, was ${duration(was)}`;
}

export function SkillToolCard({
  result,
  chatId,
  waitKey = null,
  agentWaiting = false,
  pinned = false,
  answer = null,
  onAnswer = noop,
}: ToolCardProps) {
  const outcome = result ? parseOutcome(result) : null;
  // a call still blocking has no result: its card is the app's pending one, by the id the pane got
  // with `card-waiting` (the result's marker, if the wait runs out, names the same id)
  const reviewId =
    outcome?.status === "review" ? outcome.reviewId : result === null ? waitKey : null;
  if (reviewId) {
    return (
      <ReviewCard
        key={reviewId}
        reviewId={reviewId}
        chatId={chatId}
        pinned={pinned}
        agentWaiting={agentWaiting}
        answer={answer}
        onAnswer={onAnswer}
      />
    );
  }
  if (!outcome) return null;
  if (outcome.status === "written" && outcome.folder) return <CreatedCard outcome={outcome} />;
  return null;
}

/** Why a run's card is there, as its heading: the skill's name, then the reason. */
function Reason({ name, reason }: { name: string; reason: CardReason }) {
  const skill = <span className="font-mono">{name}</span>;
  if (reason.kind === "secrets") {
    return (
      <>
        {skill} uses your secrets{" "}
        {reason.names.map((n, i) => (
          <span key={n}>
            {i > 0 && ", "}
            <span className="font-mono">{n}</span>
          </span>
        ))}
        : approve this run
      </>
    );
  }
  if (reason.kind === "folders") {
    return <>{skill} reads folders of your home folder: approve this run</>;
  }
  if (reason.kind === "vault") {
    return <>{skill} reads your whole vault and uses the network: approve this run</>;
  }
  if (reason.kind === "keepData") {
    return <>{skill}: keep these changes?</>;
  }
  return (
    <>
      {skill} {reason.kind === "changed" ? "changed since you approved it" : "isn't approved yet"}
    </>
  );
}

/** The answer as the pane keeps it (one opaque word per wait): what the user chose and whether the
 *  app told the agent. */
type AnswerKind =
  | "approved"
  | "once"
  | "chat"
  | "unsaved"
  | "denied"
  | "kept"
  | "keptchat"
  | "keptproject"
  | "discarded";
const encodeAnswer = (kind: AnswerKind, told: boolean) => (told ? `${kind}:told` : kind);
function decodeAnswer(answer: string): { kind: AnswerKind; told: boolean } {
  const [kind = "approved", told] = answer.split(":");
  return { kind: kind as AnswerKind, told: told === "told" };
}

/** Waiting: the form, pinned at the bottom of the chat. Answered (or gone): one line under the row,
 *  with no read of the app. */
function ReviewCard({
  reviewId,
  chatId,
  pinned,
  agentWaiting,
  answer,
  onAnswer,
}: {
  reviewId: string;
  chatId: string | null;
  pinned: boolean;
  agentWaiting: boolean;
  answer: string | null;
  onAnswer: (answer: string) => void;
}) {
  if (answer === "notkept") {
    return <p className="ml-8 mt-1 text-[12px] text-[var(--text-muted)]">{NOT_KEPT}</p>;
  }
  if (answer === "gone") {
    return (
      <p className="ml-8 mt-1 text-[12px] text-[var(--text-muted)]">
        This review is gone. Ask the agent to call again.
      </p>
    );
  }
  if (answer) {
    const { kind, told } = decodeAnswer(answer);
    const head =
      kind === "discarded"
        ? "Discarded."
        : kind === "kept"
          ? "Kept."
          : kind === "keptchat"
            ? "Kept for this chat."
            : kind === "keptproject"
              ? "Kept for this project."
              : kind === "denied"
                ? "Not approved."
                : kind === "unsaved"
                  ? "Allowed once: it could not be saved, so it will ask again."
                  : kind === "once"
                    ? "Allowed once."
                    : kind === "chat"
                      ? "Allowed for this chat."
                      : "Approved.";
    // a keep card is answered in its run's own call: nothing for the agent to call again
    const tail = told
      ? "The agent was told."
      : kind === "kept" || kind === "keptchat" || kind === "keptproject" || kind === "discarded"
        ? ""
        : kind === "denied"
          ? "Nothing was written."
          : "Tell the agent to go on: it calls again and the change is made.";
    return (
      <p data-skill-review-done className="ml-8 mt-1 text-[12px] text-[var(--text-muted)]">
        {tail ? `${head} ${tail}` : head}
      </p>
    );
  }
  return (
    <PendingReview
      reviewId={reviewId}
      chatId={chatId}
      pinned={pinned}
      agentWaiting={agentWaiting}
      onAnswer={onAnswer}
    />
  );
}

/** What a skill write does to the network, and (when it asks for it) the user's Online / Offline:
 *  only what they leave is written to `writer-network`, so refusing writes the rest without it. */
function NetworkChoice({
  preview,
  refuse,
  onRefuse,
}: {
  preview: Preview;
  refuse: boolean;
  onRefuse: (refuse: boolean) => void;
}) {
  const asks = preview.online;
  const option = (value: boolean, label: string) => (
    <button
      type="button"
      role="radio"
      aria-checked={refuse === value}
      data-skill-network-option={value ? "refuse" : "allow"}
      onClick={() => onRefuse(value)}
      className={`rounded-md border px-1.5 py-0.5 text-[11.5px] ${
        refuse === value
          ? "border-[var(--link-color)] text-[var(--text-primary)]"
          : "border-[var(--line-subtle)] text-[var(--text-muted)]"
      }`}
    >
      {label}
    </button>
  );
  return (
    <div data-skill-card-network>
      <div className="flex flex-wrap items-baseline gap-x-2">
        <span data-skill-network-state>
          {!asks
            ? "No longer uses the network"
            : refuse
              ? "Won't use the network"
              : preview.kind === "create" || preview.wasOnline
                ? "Uses the network"
                : "Now uses the network"}
        </span>
        {asks && (
          <span role="radiogroup" aria-label="Network" className="inline-flex gap-1">
            {option(false, "Online")}
            {option(true, "Offline")}
          </span>
        )}
      </div>
      {asks && preview.onlineBlocked && (
        <p data-skill-network-blocked className="text-[11.5px] text-[var(--text-muted)]">
          {preview.onlineBlocked}
        </p>
      )}
    </div>
  );
}

function PendingReview({
  reviewId,
  chatId,
  pinned,
  agentWaiting,
  onAnswer,
}: {
  reviewId: string;
  chatId: string | null;
  pinned: boolean;
  agentWaiting: boolean;
  onAnswer: (answer: string) => void;
}) {
  const [preview, setPreview] = useState<Preview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  // Read-only / Read and write per folder row; the answer carries what the user made stricter
  const modes = useFolderModes(preview?.folders ?? NO_FOLDERS);
  // the pane hands a new callback every render; the load must not run again for it
  const answerRef = useRef(onAnswer);
  useEffect(() => {
    answerRef.current = onAnswer;
  });
  const [stored, setStored] = useState<ReadonlySet<string>>(new Set());
  // the user refuses the network a skill write asks for: the skill is written without it
  const [refuseNetwork, setRefuseNetwork] = useState(false);
  // a run's details start open when a file carries hidden characters, so the warning on the
  // card is always seen before approving (the spoiler is the user's to close after that)
  const [detailsOpen, setDetailsOpen] = useState(false);
  useEffect(() => {
    if (preview?.files.some((f) => hasHidden(f.text))) setDetailsOpen(true);
  }, [preview]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    const refreshStored = () =>
      skillsSecretNames(chatId)
        .then((n) => live && setStored(new Set(n)))
        .catch(() => live && setStored(new Set()));
    skillsReviewGet(reviewId, chatId)
      .then((p) => live && setPreview(p))
      .catch((e) => {
        if (!live) return;
        // only the app's own "gone" settles the card; any other failure is shown, with a Retry
        if (isReviewNotKept(e)) answerRef.current("notkept");
        else if (isReviewGone(e)) answerRef.current("gone");
        else setLoadError(String(e));
      });
    void refreshStored();
    // the entry window stored a value: the row says "Already stored"
    let off: (() => void) | null = null;
    onSecretEntryDone(() => void refreshStored()).then(
      (un) => (live ? (off = un) : un()),
      () => {},
    );
    return () => {
      live = false;
      off?.();
    };
  }, [reviewId, chatId, attempt]);

  async function saveSecret(name: string) {
    setError(null);
    try {
      await skillsOpenSecretEntry(reviewId, name, chatId);
    } catch (e) {
      // the chat's limit, a muted chat or a name the card does not show: said, nothing opened
      setError(secretErrorText(e));
    }
  }

  async function answer(allow: boolean, scope: RememberScope = "once") {
    if (!preview) return;
    const remember = scope === "project";
    const keep = preview.kind === "keep";
    setBusy(true);
    setError(null);
    try {
      const { recorded, notSaved, forChat, told } = await skillsReviewAnswer({
        id: reviewId,
        chat: chatId,
        allow,
        always: allow && remember,
        forChat: allow && scope === "chat",
        readOnly: allow ? modes.readOnly : [],
        offline: allow && refuseNetwork,
      });
      // remembering asked and not confirmed in the native dialog: the run is allowed this once
      // a keep card says where the yes was kept (a declined dialog or a record gone meanwhile:
      // kept this time only), never "Allowed" or "Approved"
      const keptAt: AnswerKind =
        scope === "chat" && forChat
          ? "keptchat"
          : scope === "project" && recorded
            ? "keptproject"
            : "kept";
      onAnswer(
        encodeAnswer(
          !allow
            ? keep
              ? "discarded"
              : "denied"
            : keep
              ? keptAt
              : notSaved
                ? "unsaved"
                : scope === "chat"
                  ? forChat
                    ? "chat"
                    : "once"
                  : remember && !recorded
                    ? keep
                      ? "kept"
                      : "once"
                    : scope === "once" && keep
                      ? "kept"
                      : "approved",
          told,
        ),
      );
    } catch (e) {
      if (isReviewNotKept(e)) {
        onAnswer("notkept");
        return;
      }
      if (isReviewGone(e)) {
        onAnswer("gone");
        return;
      }
      logger.warn("skills", "the review answer was not taken");
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  if (loadError) {
    return (
      <div role="alert" className="mt-1 space-y-1 text-[12px] text-[var(--danger)]">
        <p>{loadError}</p>
        <button
          type="button"
          className="underline"
          onClick={() => {
            setLoadError(null);
            setAttempt((n) => n + 1);
          }}
        >
          Retry
        </button>
      </div>
    );
  }
  if (!preview) return null;
  const run = preview.kind === "run";
  // the keep card answers with Keep / Discard; its scopes are the run card's own
  const keep = preview.kind === "keep";
  const card = preview.run;
  // a run's card leads with the skill's name and its arguments; the reads, the folder rows,
  // the skill's files and its secrets are the details behind the spoiler (a write's card
  // shows its diff where it is: the diff is the review)
  const detailSections = (
    <>
      {run && preview.reads.length > 0 && (
        <div data-skill-reads>
          <div className="mb-0.5 text-[11.5px] text-[var(--text-muted)]">Reads</div>
          <pre className={PRE}>{preview.reads.join("\n")}</pre>
        </div>
      )}
      {preview.folders.length > 0 && (
        <div data-skill-card-folders>
          <div className="mb-0.5 text-[11.5px] text-[var(--text-muted)]">
            {run ? "Folders this skill declares" : "Folders this skill asks for"}
          </div>
          <FolderGrants folders={preview.folders} modes={modes} />
        </div>
      )}
      {preview.info.length > 0 && (
        <div data-skill-card-info>
          <FolderGrants folders={preview.info} />
        </div>
      )}
      {!run && (preview.online || preview.wasOnline) && (
        <NetworkChoice preview={preview} refuse={refuseNetwork} onRefuse={setRefuseNetwork} />
      )}
      <ReviewFiles preview={preview} />
      {preview.hints.map((h) => (
        <p key={h} className="text-[11.5px] text-[var(--text-muted)]">
          {h}
        </p>
      ))}
      {preview.secrets.length > 0 && (
        <div data-skill-card-secrets>
          <div className="mb-1 font-medium">
            {run ? "Secrets this skill declares" : "Secrets the script needs"}
          </div>
          {preview.secrets.map((name) => (
            <SecretRow
              key={name}
              name={name}
              stored={stored.has(name)}
              storedLabel="Already stored · granted to Agent"
              onSave={() => void saveSecret(name)}
            />
          ))}
          <p className="text-[11.5px] text-[var(--text-muted)]">
            The agent never sees these values. Only Writer stores them, in your system keychain.
          </p>
        </div>
      )}
    </>
  );
  return (
    <div
      data-skill-card
      role="group"
      aria-label="Review"
      className={`${pinned ? "" : "ml-8 "}mt-1 space-y-2 rounded-xl border border-[var(--agent-warn)] bg-[var(--surface-card)] p-3 text-[12.5px]`}
    >
      {agentWaiting && <AgentWaiting />}
      <div className="flex flex-wrap items-center gap-1.5">
        {card ? (
          <strong data-skill-card-reason className="font-medium">
            <Reason name={preview.name} reason={card.reason} />
          </strong>
        ) : (
          <strong className="font-medium">
            {TITLE[preview.kind] ?? "Skill"} <span className="font-mono">{preview.name}</span>
          </strong>
        )}
        <span className="rounded-full bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]">
          {preview.place === "vault" ? "Vault" : `Project · ${preview.place}`}
        </span>
        {run && preview.online && (
          <span className="rounded-full bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]">
            Uses the network
          </span>
        )}
        {preview.timeoutSecs != null && (
          <span
            data-skill-card-timeout
            className="rounded-full bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]"
          >
            {runTimeLabel(preview.timeoutSecs, preview.wasTimeoutSecs)}
          </span>
        )}
        {preview.userWritten && (
          <span className="rounded-full bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]">
            You wrote this skill
          </span>
        )}
      </div>
      {run && preview.online && preview.onlineBlocked && (
        <p data-skill-network-blocked className="text-[11.5px] text-[var(--text-muted)]">
          {preview.onlineBlocked}
        </p>
      )}
      {run && preview.args.length > 0 && (
        <div>
          <div className="mb-0.5 text-[11.5px] text-[var(--text-muted)]">Arguments</div>
          <pre className={PRE}>{preview.args.map((a) => JSON.stringify(a)).join("\n")}</pre>
        </div>
      )}
      {run ? (
        <details
          data-skill-card-details
          className="[&>summary]:cursor-pointer"
          open={detailsOpen}
          onToggle={(e) => setDetailsOpen(e.currentTarget.open)}
        >
          <summary className="text-[11.5px] text-[var(--text-muted)]">
            Details
            {preview.secrets.length > 0
              ? " · secrets and folders this skill uses, and its files"
              : " · folders this skill uses, and its files"}
          </summary>
          <div className="mt-2 space-y-2">{detailSections}</div>
        </details>
      ) : (
        detailSections
      )}
      {card?.always && (
        <p data-skill-remember-hint className="text-[11.5px] text-[var(--text-muted)]">
          {keep
            ? "Later runs keep such changes with no card."
            : "Allow for this chat or this project remembers this skill until its files change."}
        </p>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-[var(--danger)]">
          {error}
        </p>
      )}
      <div className="flex gap-2">
        {card?.always ? (
          // every route: Approve is this run only; the rest is remembered, and says who can use it
          <SplitButton
            data-skill-approve-split
            label={keep ? "Keep" : "Approve"}
            onClick={() => void answer(true)}
            menuLabel="More ways to allow"
            disabled={busy}
            className={APPROVE_SPLIT}
            items={[
              // the same scopes on the keep card, only the place its run's approval is held
              // (`RunCard.only`); the shell notes are about running, not data
              ...(card.only !== "project"
                ? [
                    {
                      label: `${keep ? "Keep" : "Allow"} for this chat`,
                      onSelect: () => void answer(true, "chat"),
                      note: keep ? undefined : CHAT_NOTE,
                    },
                  ]
                : []),
              ...(card.only !== "chat"
                ? [
                    {
                      label: `${keep ? "Keep" : "Allow"} for this project`,
                      onSelect: () => void answer(true, "project"),
                      note: keep ? undefined : PROJECT_NOTE,
                    },
                  ]
                : []),
            ]}
          />
        ) : (
          <button
            type="button"
            disabled={busy}
            onClick={() => void answer(true)}
            className={APPROVE}
          >
            {keep ? "Keep" : "Approve"}
          </button>
        )}
        <button
          type="button"
          disabled={busy}
          onClick={() => void answer(false)}
          className="rounded-md px-2.5 py-1 text-[var(--text-muted)]"
        >
          {keep ? "Discard" : "Deny"}
        </button>
      </div>
    </div>
  );
}

/** "Skill created", after the write: its name and place, with Open, Switch off and Delete. */
function CreatedCard({ outcome }: { outcome: Outcome }) {
  const [done, setDone] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const root = useWorkspaceStore((s) => s.root);
  const folder = outcome.folder ?? "";
  return (
    <div
      data-skill-created
      className="ml-8 mt-1 flex flex-wrap items-center gap-2 rounded-lg border border-[var(--line-subtle)] px-2.5 py-1.5 text-[12.5px]"
    >
      <span>
        Skill {outcome.update ? "updated" : "created"}:{" "}
        <span className="font-mono">{outcome.name}</span>{" "}
        <span className="text-[var(--text-muted)]">
          {outcome.place === "vault" ? "in the vault" : `in ${outcome.place}`}
        </span>
      </span>
      {done ? (
        <span className="text-[var(--text-muted)]">{done}</span>
      ) : (
        <span className="ml-auto flex gap-2">
          <button
            type="button"
            className="underline"
            onClick={() => {
              // the folder is vault-relative; the app opens absolute paths, beside the chat
              setProblem(null);
              Promise.resolve()
                .then(() => {
                  if (!root) throw new Error("No vault is open.");
                  return openPath(absoluteInVault(`${folder}/SKILL.md`, root), "new-tab-active");
                })
                .catch((e) => {
                  logger.warn("skills", `the skill could not be opened: ${String(e)}`);
                  setProblem(`It could not be opened: ${String(e)}`);
                });
            }}
          >
            Open
          </button>
          <button
            type="button"
            className="underline"
            onClick={() =>
              void skillsSetEnabled(scopeOf(outcome.place), folder, outcome.name, false).then(() =>
                setDone("Switched off"),
              )
            }
          >
            Switch off
          </button>
          <button
            type="button"
            className="text-[var(--danger)] underline"
            onClick={() => void skillsDelete(folder).then(() => setDone("Moved to the trash"))}
          >
            Delete
          </button>
        </span>
      )}
      {problem && (
        <span role="alert" className="basis-full text-[var(--danger)]">
          {problem}
        </span>
      )}
    </div>
  );
}
