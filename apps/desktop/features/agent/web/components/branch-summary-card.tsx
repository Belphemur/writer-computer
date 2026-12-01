import { Cancel01Icon } from "@hugeicons/core-free-icons";
import { useEffect, useMemo, useState } from "react";
import {
  cancelAgentBranch,
  dropAgentBranch,
  retryAgentBranch,
  setAgentDraft,
} from "@features/agent/web/hooks/agent-api";
import {
  useAgentDraft,
  useBranching,
  useBranchLoad,
  useBranchOrigin,
  useBranchSummaryRef,
  useChatTitle,
} from "@features/agent/web/hooks/use-agent";
import { branchSummaryLabel } from "@features/agent/web/lib/context-text";
import type { ChatId } from "@features/agent/web/lib/events";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import type { TextBlock } from "@features/agent/web/lib/transcript";
import { useChatFamilyStore } from "@features/agent/web/stores/chat-family-store";
import { Ico } from "./agent-icon";
import { AssistantText } from "./assistant-text";
import { BranchSummaryEditor } from "./branch-summary-editor";
import { chatLinkHandlers } from "./branch-links";

/** What the card shows of a summary. */
export type SummaryView = { chatId: ChatId; title: string; text: string; replay: boolean };

/** Where the card is in its life: the draft the new chat starts with (not sent, editable), the
 *  summary being written, the one that could not be made, or the summary as the first message
 *  carried it. */
export type CardState =
  | { kind: "sent" }
  | { kind: "draft"; onSave: (text: string) => void; onDrop: () => void }
  | {
      kind: "loading";
      agent: string;
      startedAt: number;
      /** Cancel's replay is being fetched, not the agent's summary. */
      replaying: boolean;
      onCancel: () => void;
    }
  | {
      kind: "failed";
      error: string;
      onRetry: () => void;
      /** Another summary is being written: Retry waits for it. */
      retryDisabled: boolean;
      onDrop: () => void;
    };

const BUTTON =
  "rounded-md px-2 py-0.5 text-[11.5px] text-text-secondary hover:bg-[var(--item-hover-bg)] hover:text-text-primary";

/** Seconds since `startedAt`, ticking while the card waits (the call reports no progress, so a
 *  slow provider is visibly alive). */
function useElapsedSeconds(startedAt: number, active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [startedAt, active]);
  return Math.max(0, Math.floor((now - startedAt) / 1000));
}

function SummaryBody({ summary }: { summary: SummaryView }) {
  const block = useMemo<TextBlock>(
    () => ({
      kind: "text",
      id: `branch-summary:${summary.chatId}`,
      messageId: "",
      blockIndex: 0,
      text: summary.text,
      final: true,
    }),
    [summary.chatId, summary.text],
  );
  // rendered like an answer: its [[links]] open notes through link-activation
  return <AssistantText block={block} />;
}

/**
 * The summary a branched chat starts from, ONE component in every state (the ADR 2026-12-01
 * addendum): the draft card, first item of the new chat's transcript under "Branched from"
 * (tag "Not sent", Edit, the x that drops it), the same card while the summary is written
 * (an indeterminate bar on its top edge, the seconds, Cancel) or when it failed (Retry), and the
 * sent block of the first message.
 */
export function BranchSummaryCard({
  parentId,
  title,
  summary,
  state,
}: {
  parentId: ChatId;
  title: string;
  /** Absent while it is written or after it failed. */
  summary?: SummaryView;
  state: CardState;
}) {
  const [editing, setEditing] = useState(false);
  const loading = state.kind === "loading";
  const seconds = useElapsedSeconds(loading ? state.startedAt : 0, loading);
  const label = branchSummaryLabel({ title, replay: summary?.replay ?? false });
  return (
    <section
      data-agent-branch-summary
      data-agent-branch-state={state.kind}
      aria-busy={loading || undefined}
      aria-label={label}
      className="relative overflow-clip rounded-xl border border-[var(--line-subtle)] bg-[var(--surface-card)] px-3 py-2.5"
    >
      {loading && (
        <div role="progressbar" aria-label="Writing summary" className="agent-progress">
          <span />
        </div>
      )}
      <div className="mb-1.5 flex flex-wrap items-center gap-1.5 text-[11.5px]">
        <button
          type="button"
          data-agent-branch-link
          {...chatLinkHandlers(parentId)}
          {...(summary?.replay ? { "data-agent-branch-replay": "" } : {})}
          className={`min-w-0 truncate font-medium hover:underline ${
            summary?.replay ? "text-[var(--agent-warn)]" : "text-text-secondary"
          }`}
        >
          {label}
        </button>
        {state.kind === "draft" && (
          <span
            data-agent-branch-unsent
            className="rounded bg-[var(--surface-subtle)] px-1.5 py-0.5 text-[10.5px] text-text-muted"
          >
            Not sent
          </span>
        )}
        <span className="flex-1" />
        {state.kind === "draft" && !editing && (
          <button
            type="button"
            data-agent-branch-edit
            onClick={() => setEditing(true)}
            className={BUTTON}
          >
            Edit
          </button>
        )}
        {(state.kind === "failed" || (state.kind === "draft" && !editing)) && (
          <button
            type="button"
            aria-label="Drop the summary"
            data-agent-branch-drop
            onClick={state.onDrop}
            className="rounded p-0.5 text-text-muted hover:bg-[var(--item-hover-bg)] hover:text-text-primary"
          >
            <Ico icon={Cancel01Icon} size={12} />
          </button>
        )}
      </div>
      {state.kind === "loading" && (
        <div className="flex items-center gap-2 text-[12.5px] text-text-muted">
          <span role="status" data-agent-branch-writing className="min-w-0 flex-1">
            {state.replaying
              ? "Getting the replay…"
              : `Writing summary with ${state.agent} · ${seconds}s`}
          </span>
          <button
            type="button"
            data-agent-branch-cancel
            onClick={state.onCancel}
            className={BUTTON}
          >
            Cancel
          </button>
        </div>
      )}
      {state.kind === "failed" && (
        <div role="alert" className="flex items-center gap-2 text-[12.5px] text-text-muted">
          <span data-agent-branch-error className="min-w-0 flex-1">
            {state.error}
          </span>
          <button
            type="button"
            data-agent-branch-retry
            disabled={state.retryDisabled}
            title={state.retryDisabled ? "Another summary is being written" : undefined}
            onClick={state.onRetry}
            className={`${BUTTON} disabled:opacity-50`}
          >
            Retry
          </button>
        </div>
      )}
      {summary &&
        (state.kind === "draft" && editing ? (
          <BranchSummaryEditor
            text={summary.text}
            onCancel={() => setEditing(false)}
            onSave={(text) => {
              state.onSave(text);
              setEditing(false);
            }}
          />
        ) : (
          <SummaryBody summary={summary} />
        ))}
    </section>
  );
}

/** The new chat's own card: the summary in its draft (or the wait for it), `null` for a chat
 *  with neither. */
export function BranchDraftCard({ chatId }: { chatId: ChatId }) {
  const origin = useBranchOrigin(chatId);
  const load = useBranchLoad(chatId);
  const ref = useBranchSummaryRef(chatId);
  const draft = useAgentDraft(chatId);
  const branching = useBranching();
  const parentId = origin?.parentId ?? ref?.chatId;
  const family = useChatFamilyStore((s) => (parentId ? s.byId[parentId]?.title : undefined));
  const open = useChatTitle(parentId ?? "");
  const agent = backendOrDefault(load?.request.parentBackend ?? null).label;
  if (!parentId || (!load && !ref)) return null;
  const title = ref?.title ?? (family || open || "earlier chat");
  const summary = ref && {
    chatId: ref.chatId,
    title: ref.title,
    text: ref.text,
    replay: ref.replay,
  };
  const mentions = draft?.mentions ?? [];
  if (load?.status === "loading") {
    return (
      <BranchSummaryCard
        parentId={parentId}
        title={title}
        state={{
          kind: "loading",
          agent,
          startedAt: load.startedAt,
          replaying: load.replaying === true,
          onCancel: () => void cancelAgentBranch(chatId),
        }}
      />
    );
  }
  if (load?.status === "failed") {
    return (
      <BranchSummaryCard
        parentId={parentId}
        title={title}
        state={{
          kind: "failed",
          error: load.error ?? "Could not write the summary",
          onRetry: () => void retryAgentBranch(chatId),
          retryDisabled: branching !== null,
          onDrop: () => dropAgentBranch(chatId),
        }}
      />
    );
  }
  return (
    <BranchSummaryCard
      parentId={parentId}
      title={title}
      summary={summary}
      state={{
        kind: "draft",
        onSave: (text) =>
          setAgentDraft(chatId, {
            mentions: mentions.map((m) => (m === ref ? { ...ref!, text } : m)),
          }),
        // the chat stays branched (its parent is in its note); only the summary goes
        onDrop: () => setAgentDraft(chatId, { mentions: mentions.filter((m) => m !== ref) }),
      }}
    />
  );
}

/** Whether the new chat shows its summary card (the summary or the wait for it): the pane draws it
 *  as the first item and the composer asks for the first message. */
export function useShowsBranchCard(chatId: ChatId | null): boolean {
  const load = useBranchLoad(chatId ?? "");
  const ref = useBranchSummaryRef(chatId ?? "");
  return !!load || !!ref;
}
