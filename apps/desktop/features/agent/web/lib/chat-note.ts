/**
 * The chat note format: serialise a chat to markdown and parse it back. Rust owns the files
 * (`src-tauri/src/agent/chat_store.rs`) and reads the same format; both sides are pinned by the
 * golden notes in `tests/fixtures/agent-chat-notes/`. Spec: `SPECs/native-agent-spec.md`
 * section 9.
 *
 * Pure: no IO, no Tauri. Notes hold text the user sent and the agent answered, a one-line list of
 * attached paths per message and a capped tool trail; never tool output or note contents.
 */
import { backendOrDefault } from "./backends";
import { isQuoteRef, stripQuotes } from "./inline-quote";
import {
  LINK_SHOWS,
  MAX_TOOL_INPUT_CHARS,
  WRITER_FIELD_CAPS,
  truncate,
  writerCommandOf,
  writerCommandSpec,
  type WriterCommandSpec,
} from "./tool-kinds";
import { parse as parseYaml } from "yaml";
import handoffSpec from "@shared/agent-chat-handoff.json";
import { embedLine } from "@/lib/attachments";
import { replayedLine } from "./chat-files";
import { keptReport } from "./subagents";
import type {
  AgentEvent,
  ContextRef,
  QuestionAnswer,
  QuestionResolution,
  TitleSource,
  ToolOutcome,
  FileChangeSummary,
  TurnChangesSummary,
  TurnFinishReason,
} from "./events";

export const ESCAPE = "\u200B";
export const DEFAULT_REPLAY_TOKENS = 8000;

export type ChatNoteUsage = { inputTokens: number; outputTokens: number; costUsd: number };

/** One quoted selection of a user message: what was sent, so a reopened chat renders the same
 *  blockquote. The Rust store ignores the key (its `writer:msg` reader takes the fields it
 *  knows), so the format stays shared. */
export type ChatNoteSelection = {
  path: string;
  from: number;
  to: number;
  text: string;
};

/** The selections of a message's refs, as the note stores them and the card renders them: the
 *  one mapping ref → stored shape (the serializer and the reopened-chat builder share it, so
 *  they cannot drift). */
export function selectionQuotes(refs: readonly ContextRef[], text: string): ChatNoteSelection[] {
  // an inline quote's footer entry has no text of its own: it is in the message text
  return refs.flatMap((r) =>
    r.kind === "selection" && !isQuoteRef(r, text)
      ? [{ path: r.path, from: r.fromLine, to: r.toLine, text: r.text }]
      : [],
  );
}

/** Back from the stored shape: the refs a reopened chat renders the same blockquotes from. */
export function selectionRefs(selections: readonly ChatNoteSelection[]): ContextRef[] {
  return selections.map((s) => ({
    kind: "selection",
    path: s.path,
    text: s.text,
    fromLine: s.from,
    toLine: s.to,
  }));
}

/** The branch summary a message carried (the first message of a branched chat): the text the
 *  agent was sent, kept in the message's `writer:msg` comment like the selections, so a reopened
 *  chat shows the same quote. Rust ignores the key. */
export type ChatNoteSummary = { chatId: string; title: string; text: string; replay: boolean };

export function summaryQuotes(refs: readonly ContextRef[]): ChatNoteSummary[] {
  return refs.flatMap((r) =>
    r.kind === "branch-summary"
      ? [{ chatId: r.chatId, title: r.title, text: r.text, replay: r.replay }]
      : [],
  );
}

export function summaryRefs(summaries: readonly ChatNoteSummary[]): ContextRef[] {
  return summaries.map((s) => ({ kind: "branch-summary", ...s }));
}

/** Frontmatter, in the wire names of the golden `*.parsed.json` files. */
export type ChatNoteMeta = {
  chatId: string;
  title: string;
  /** True once the user renamed the chat: saves then keep the title. */
  titleRenamed: boolean;
  /** True once an automatic title was applied: saves then keep it too. See `titleSourceOf`. */
  titleAuto: boolean;
  backend: string | null;
  sessionId: string | null;
  /** Project name or id, for humans. */
  project: string | null;
  /** Vault-relative project folder; null for a vault-root chat. Decides where the note lives. */
  projectPath: string | null;
  cliVersion: string | null;
  model: string | null;
  /** The chat explicitly chose the backend's default ("Agent default"): `writer-chat-model` is
   *  written empty, which also clears a previously saved model. Absent: no chat choice (a note
   *  without the property) — the settings' default applies. */
  modelDefault?: true;
  createdAt: number;
  updatedAt: number;
  turns: number;
  pinned: boolean;
  archivedAt: number | null;
  usage: ChatNoteUsage | null;
  /** First user message on one line, for history search. */
  preview: string | null;
  /** A branched chat (ADR 2026-12-01): its parent's chat id, the message it branched after
   *  (absent: the end of the parent) and when. Absent in a chat that was not branched. The
   *  `branched-from` wiki link that shows it to the graph is an ordinary frontmatter property the
   *  note keeps in `extraFrontmatter`. */
  parentId?: string;
  branchMessage?: string;
  branchedAt?: number;
  /** Ownership keys (spec `SPECS/server-mode-spec.md` 3.1); absent/null on a legacy unowned note. */
  owner?: string | null;
  ownerEpoch?: number | null;
  ownerAt?: number | null;
};

/** The trailing `<!-- writer:handoff {...} -->` comment a handoff leaves at the end of the body
 *  (spec 3.3 step 4). Carried as its own doc field, never part of a message's text. */
export type HandoffComment = {
  from: string;
  fromName?: string;
  to: string;
  epoch: number;
  at: number;
  source: "agent" | "replay";
  reason?: string;
  summary: string;
};

export const MAX_HANDOFF_DEVICE_ID_CHARS = handoffSpec.deviceIdChars;
export const MAX_HANDOFF_FROM_NAME_CHARS = handoffSpec.fromNameChars;
export const MAX_HANDOFF_REASON_CHARS = handoffSpec.reasonChars;
const MAX_HANDOFF_SUMMARY_CHARS = handoffSpec.summaryChars;

export type ChatNoteTool = {
  id: string;
  tool: string;
  /** The input when its JSON is at most 500 chars, else a truncated string. */
  input: unknown;
  outcome: ToolOutcome;
  /** The launch call of the sub-agent run that made this call (absent: the main agent). A note
   *  without it still opens: the rows are then listed flat. */
  parent?: string;
  /** A question to the user: how it ended and what was answered (the questions themselves are in
   *  the answers, by text). Absent on other calls. */
  ask?: ChatNoteAsk;
  /** On a launch call: who ran and its closing answer. Absent on notes written before cards. */
  sub?: ChatNoteSubagent;
  /** A call of another server's tool named like Writer's (ADR 2026-12-15): it stays someone
   *  else's when the note is read back. Absent on Writer's own calls and every other tool. */
  foreign?: true;
  /** A shell call the backend read as a bare `writer <command>` (ADR 2026-12-16): a reopened chat
   *  shows the same Writer row. Its arguments capped field by field (`capWriterArgs`). */
  writerCommand?: { command: string; input: unknown; streamed: string[]; vault?: string };
};

export type ChatNoteAsk = {
  status: QuestionResolution;
  answers: QuestionAnswer[];
};

export type ChatNoteSubagent = {
  /** The registry role id; null for a type Writer does not define. */
  role: string | null;
  /** The sub-agent type as the call named it. */
  name: string;
  /** The tier's model as launched. */
  model: string | null;
  /** The model the run really ran on (latest), when its messages said. Absent on older notes. */
  ranOn?: string;
  /** How the run ended, as the backend reported it; absent: it never reported (a reopened chat
   *  shows it as interrupted, never done). With `resumes`, the latest run's. */
  status?: "completed" | "failed" | "stopped";
  /** The run's final report, cut at `MAX_SUBAGENT_SUMMARY_CHARS` (16 KiB; notes written before
   *  kept 500 characters) (the latest run's). */
  summary?: string;
  /** The run was cut off (its process went away) and has not been resumed since: the note's way
   *  to know it ended, as `status` is only written for a real end. */
  interrupted?: true;
  /** Each time the run was resumed, in order: how many of its tool calls came before, and the
   *  report of the run that ended there. Absent on older notes and on runs never resumed. */
  resumes?: ChatNoteResume[];
};

/** One restart of a run: how many of its tool calls, over the whole chat, came before it, the
 *  report of the run that ended there, and whether that run had been cut off instead. */
export type ChatNoteResume = { at: number; summary?: string; interrupted?: true };

/** Records a sub-agent event on a note's run: its model, a final state once, then its report once,
 *  and a resume (`running` after an end) as a new entry that moves the earlier report aside.
 *  `calls` is how many tool calls the run had made when the event came: where a resume begins.
 *  The one place that decides what the note keeps of a run's life. */
export function applySubagentEvent(
  sub: ChatNoteSubagent,
  ev: Extract<AgentEvent, { type: "subagent-status" | "subagent-model" }>,
  calls: number,
): boolean {
  if (ev.type === "subagent-model") {
    if (sub.ranOn === ev.model) return false;
    sub.ranOn = ev.model;
    return true;
  }
  let changed = false;
  if (ev.status === "running") {
    // a resume: only a run the note saw end (or cut off) can be resumed
    if (!sub.status && !sub.interrupted) return false;
    const resume: ChatNoteResume = { at: calls };
    if (sub.summary) resume.summary = sub.summary;
    if (sub.interrupted) resume.interrupted = true;
    sub.resumes = [...(sub.resumes ?? []), resume];
    delete sub.status;
    delete sub.summary;
    delete sub.interrupted;
    return true;
  }
  if (ev.status === "interrupted" && !sub.status && !sub.interrupted) {
    sub.interrupted = true;
    changed = true;
  }
  if (
    !sub.status &&
    (ev.status === "completed" || ev.status === "failed" || ev.status === "stopped")
  ) {
    sub.status = ev.status;
    delete sub.interrupted;
    changed = true;
  }
  if (ev.report && !sub.summary) {
    sub.summary = keptReport(ev.report);
    changed = true;
  }
  return changed;
}

/** How many tool calls the run `callId` made so far: over every message the note holds and the
 *  turn in flight. The one count behind a resume's place (`ChatNoteResume.at`), whether the
 *  event comes while its turn is open or after the run's message was written. */
export const callsOfRun = (
  written: readonly Pick<ChatNoteMessage, "tools">[],
  inFlight: readonly ChatNoteTool[],
  callId: string,
): number =>
  [...written.flatMap((m) => m.tools ?? []), ...inFlight].filter((t) => t.parent === callId).length;

export type ChatNoteMessage = {
  role: "user" | "assistant";
  id: string;
  /** Epoch ms. */
  at: number;
  /** How the turn ended (assistant only). */
  reason?: TurnFinishReason;
  text: string;
  /** What the user attached (paths and tags, never contents). */
  context?: string;
  /** The quoted text of each selection the message carried (Writer-owned, in its `writer:msg`
   *  comment): the one place selection contents live in the note. The `> context:` line keeps
   *  naming what was attached, never contents. */
  selections?: ChatNoteSelection[];
  /** The branch summary the message carried (Writer-owned, in its `writer:msg` comment). */
  summaries?: ChatNoteSummary[];
  /** Vault-relative paths of the images attached to a user message; written as `![[...]]` lines
   *  after the message comment (and listed in it), so a reopened chat shows them. */
  images?: string[];
  /** A user message sent into the running turn (a steer): `"steer":true` in its comment. Notes
   *  without the mark read as a plain message; an older Writer ignores the key. */
  steer?: boolean;
  /** A user message the backend has not taken (`"unsent":true` in its comment): written when the
   *  message is sent, cleared by the save after the backend took it, kept by a send that was
   *  stopped or failed. A reopened chat shows it as "Not sent"; the replay seed leaves it out.
   *  Notes without the mark read as delivered; an older Writer ignores the key. */
  unsent?: boolean;
  tools?: ChatNoteTool[];
  /** The "Changes" card's summary (assistant only): paths and counts, never contents. */
  changes?: TurnChangesSummary;
};

export type ChatNoteDoc = {
  meta: ChatNoteMeta;
  messages: ChatNoteMessage[];
  /** Messages dropped by the size bound. */
  trimmed: number;
  /** The notes the chat changed (paths and counts, never text): `writer:session-changes`, before
   *  the first message. */
  sessionChanges?: FileChangeSummary[];
  /** Raw frontmatter blocks the user added; written back verbatim. */
  extraFrontmatter: string;
  /** The one-shot handoff comment still at the end of the body, while the state holds it. */
  handoff?: HandoffComment;
};

/** `backend`: the chat's backend id and whether the chat id doubles as its session id. */
export const emptyMeta = (
  chatId: string,
  now: number,
  backend: { id: string; chatIdIsSession: boolean } = backendOrDefault(null),
): ChatNoteMeta => ({
  chatId,
  title: "New chat",
  titleRenamed: false,
  titleAuto: false,
  backend: backend.id,
  sessionId: backend.chatIdIsSession ? chatId : null,
  project: null,
  projectPath: null,
  cliVersion: null,
  model: null,
  createdAt: now,
  updatedAt: now,
  turns: 0,
  pinned: false,
  archivedAt: null,
  usage: null,
  preview: null,
  owner: null,
  ownerEpoch: null,
  ownerAt: null,
});

// ---------------------------------------------------------------------------------------------
// Escaping

const STRUCTURAL = /^(## user ·|## assistant ·|> context:|<!-- writer:)/;

/** The note whitespace set: JS `\s` plus U+0085 (Unicode `White_Space` plus U+FEFF), the twin
 *  of Rust `chat_fold::note_ws`. Used for edge-line trimming, context collapse, title/preview
 *  and header times so both twins agree on U+FEFF and U+0085. */
const NOTE_WS_BLANK = /^[\s\u0085]*$/;
const NOTE_WS_COLLAPSE = /[\s\u0085]+/g;
const NOTE_WS_EDGES = /^[\s\u0085]+|[\s\u0085]+$/g;

export function trimNoteWs(s: string): string {
  return s.replace(NOTE_WS_EDGES, "");
}

/** Prefix every line that would read as note structure with a zero-width space. */
export function escapeText(text: string): string {
  return text
    .split("\n")
    .map((l) => (STRUCTURAL.test(l.replace(/^\u200B+/, "")) ? ESCAPE + l : l))
    .join("\n");
}

export function unescapeLine(line: string): string {
  return line.startsWith(ESCAPE) && STRUCTURAL.test(line.replace(/^\u200B+/, ""))
    ? line.slice(1)
    : line;
}

/** Message text as stored: LF endings, no leading or trailing blank lines (an all-blank body
 *  becomes the empty string, like Rust `normalize_text`). */
export function normalizeText(text: string): string {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  let a = 0;
  let b = lines.length;
  while (a < b && NOTE_WS_BLANK.test(lines[a])) a++;
  while (b > a && NOTE_WS_BLANK.test(lines[b - 1])) b--;
  return lines.slice(a, b).join("\n");
}

// ---------------------------------------------------------------------------------------------
// Frontmatter

export const RESERVED = /^(true|false|null|yes|no|on|off|y|n|~)$/i;
const PLAIN = /^[A-Za-z0-9][A-Za-z0-9 ._/()-]*$/;
const NUMBERISH = /^[-+.]?\d[\d_.eE+:-]*$/;

function scalar(s: string): string {
  if (PLAIN.test(s) && !RESERVED.test(s) && !NUMBERISH.test(s) && !s.endsWith(" ")) return s;
  return JSON.stringify(s);
}

function fmLines(meta: ChatNoteMeta): string[] {
  const out: string[] = [];
  const str = (k: string, v: string | null) =>
    v !== null && v !== "" && out.push(`${k}: ${scalar(v)}`);
  str("writer-chat-id", meta.chatId);
  str("writer-chat-title", meta.title);
  if (meta.titleRenamed) out.push("writer-chat-renamed: true");
  if (meta.titleAuto) out.push("writer-chat-title-auto: true");
  str("writer-chat-backend", meta.backend);
  str("writer-chat-session-id", meta.sessionId);
  str("writer-chat-project", meta.project);
  str("writer-chat-project-path", meta.projectPath);
  str("writer-chat-cli-version", meta.cliVersion);
  if (meta.modelDefault) out.push('writer-chat-model: ""');
  else str("writer-chat-model", meta.model);
  out.push(`writer-chat-created: ${meta.createdAt}`);
  out.push(`writer-chat-updated: ${meta.updatedAt}`);
  out.push(`writer-chat-turns: ${meta.turns}`);
  out.push(`writer-chat-pinned: ${meta.pinned}`);
  if (meta.archivedAt !== null) out.push(`writer-chat-archived-at: ${meta.archivedAt}`);
  if (meta.usage) {
    out.push("writer-chat-usage:");
    out.push(`  inputTokens: ${meta.usage.inputTokens}`);
    out.push(`  outputTokens: ${meta.usage.outputTokens}`);
    out.push(`  costUsd: ${canonicalJsonStringify(meta.usage.costUsd)}`);
  }
  str("writer-chat-preview", meta.preview);
  str("writer-chat-owner", meta.owner ?? null);
  if (meta.ownerEpoch !== null && meta.ownerEpoch !== undefined)
    out.push(`writer-chat-owner-epoch: ${meta.ownerEpoch}`);
  if (meta.ownerAt !== null && meta.ownerAt !== undefined)
    out.push(`writer-chat-owner-at: ${meta.ownerAt}`);
  str("writer-chat-parent", meta.parentId ?? null);
  str("writer-chat-branch-message", meta.branchMessage ?? null);
  if (meta.branchedAt !== undefined) out.push(`writer-chat-branched-at: ${meta.branchedAt}`);
  return out;
}

/** Split frontmatter text into top-level `key` blocks (the key and its continuation lines). */
function splitBlocks(fm: string): { key: string; raw: string }[] {
  const blocks: { key: string; raw: string }[] = [];
  for (const line of fm.split("\n")) {
    const m =
      /^("(?:[^"\\]|\\.)*"|'(?:[^']|'')*'|[^\s\u0085#:-][^:]*?)[\s\u0085]*:(?:[\s\u0085]|$)/.exec(
        line,
      );
    if (m) blocks.push({ key: m[1].replace(/^["']|["']$/g, ""), raw: line });
    else if (blocks.length > 0) blocks[blocks.length - 1].raw += `\n${line}`;
  }
  return blocks;
}

const isOurs = (key: string) => key.startsWith("writer-chat-");

// ---------------------------------------------------------------------------------------------
// Time

const pad = (n: number) => String(n).padStart(2, "0");

/** The JS `Date` range in epoch milliseconds (`±8.64e15`), the accepted range of an `at`. */
const MAX_DATE_MS = 8_640_000_000_000_000;

function isDateMs(v: unknown): v is number {
  return typeof v === "number" && Number.isSafeInteger(v) && Math.abs(v) <= MAX_DATE_MS;
}

/** `YYYY-MM-DD HH:mm`, UTC (deterministic across machines; the exact time is in `writer:msg`).
 *  Years are zero-padded to four digits and negative years keep the Rust `{y:04}` shape. */
export function headerTime(ms: number): string {
  const d = new Date(ms);
  const year = d.getUTCFullYear();
  const y = year < 0 ? `-${String(-year).padStart(3, "0")}` : String(year).padStart(4, "0");
  return `${y}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`;
}

function parseHeaderTime(s: string): number {
  const m = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2})/.exec(s);
  return m ? Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5]) : 0;
}

// ---------------------------------------------------------------------------------------------
// Serialise

/** JSON that is safe inside an HTML comment: `<` and `>` become unicode escapes. */
function commentJson(value: unknown): string {
  return JSON.stringify(value).replace(/</g, "\\u003c").replace(/>/g, "\\u003e");
}

/** Compare two strings by Unicode code point (the twin of Rust's UTF-8 byte / code-point order). */
function compareCodePoints(a: string, b: string): number {
  const aa = Array.from(a);
  const bb = Array.from(b);
  const n = Math.min(aa.length, bb.length);
  for (let i = 0; i < n; i++) {
    const ca = aa[i]!.codePointAt(0)!;
    const cb = bb[i]!.codePointAt(0)!;
    if (ca !== cb) return ca < cb ? -1 : 1;
  }
  return aa.length - bb.length;
}

/** Canonical raw JSON: compact, object keys sorted by Unicode code point, arrays in order,
 *  strings/numbers handled by `JSON.stringify` (JS number spelling is the reference), non-finite
 *  numbers as `null`. The twin of Rust `chat_fold::write_js_json`. */
export function canonicalJsonStringify(value: unknown): string {
  if (value === null || typeof value !== "object") return JSON.stringify(value) ?? "null";
  if (Array.isArray(value)) return `[${value.map((v) => canonicalJsonStringify(v)).join(",")}]`;
  const rec = value as Record<string, unknown>;
  const keys = Object.keys(rec)
    .filter((k) => rec[k] !== undefined)
    .sort(compareCodePoints);
  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJsonStringify(rec[k])}`).join(",")}}`;
}

/** The same canonical shape as a JS value (object keys in code-point order) so that
 *  `JSON.stringify` of a note payload emits the canonical raw-JSON order. */
function canonicalizeJson(value: unknown): unknown {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map((v) => (v === undefined ? null : canonicalizeJson(v)));
  const rec = value as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const key of Object.keys(rec).sort(compareCodePoints)) {
    if (rec[key] !== undefined) out[key] = canonicalizeJson(rec[key]);
  }
  return out;
}

function clampChars(s: string, max: number): string {
  const chars = Array.from(s);
  if (chars.length <= max) return s;
  if (max <= 0) return "";
  return `${chars.slice(0, max - 1).join("")}…`;
}

const CONTROL_CHARS = /[\u0000-\u001f\u007f-\u009f]/g;
const HAS_CONTROL_CHAR = /[\u0000-\u001f\u007f-\u009f]/;

/** A handoff device id (untrusted note text) on one line and within the shared cap: control
 *  characters (newlines included) removed, the ends trimmed, and the length cut. */
function cleanHandoffId(s: string): string {
  return clampChars(trimNoteWs(s.replace(CONTROL_CHARS, "")), MAX_HANDOFF_DEVICE_ID_CHARS);
}

/** Bound the untrusted fields: `from`/`to` are single-line device ids cut to the shared cap and
 *  stripped of control characters; empty, control-carrying or oversized display name omitted (the
 *  seed falls back to the id); summary and reason cut at a character boundary with `…` when
 *  shortened. */
function sanitizeHandoff(c: HandoffComment): HandoffComment {
  const from = cleanHandoffId(c.from);
  const to = cleanHandoffId(c.to);
  const fromName =
    c.fromName == null ||
    Array.from(c.fromName).length > MAX_HANDOFF_FROM_NAME_CHARS ||
    trimNoteWs(c.fromName) === "" ||
    HAS_CONTROL_CHAR.test(c.fromName)
      ? undefined
      : c.fromName;
  const reason = c.reason == null ? undefined : clampChars(c.reason, MAX_HANDOFF_REASON_CHARS);
  // only the Rust `HandoffComment` fields, in its struct order: unknown JSON keys are dropped
  return {
    from,
    ...(fromName !== undefined ? { fromName } : {}),
    to,
    epoch: c.epoch,
    at: c.at,
    source: c.source,
    ...(reason !== undefined ? { reason } : {}),
    summary: clampChars(c.summary, MAX_HANDOFF_SUMMARY_CHARS),
  };
}

/** The trailing comment line in its one canonical key order (shared `fields` order), escaped
 *  like `writer:msg`. */
export function handoffCommentLine(comment: HandoffComment): string {
  const c = sanitizeHandoff(comment);
  const values: Record<string, unknown> = {
    from: c.from,
    fromName: c.fromName,
    to: c.to,
    epoch: c.epoch,
    at: c.at,
    source: c.source,
    reason: c.reason,
    summary: c.summary,
  };
  const msg: Record<string, unknown> = {};
  for (const field of handoffSpec.fields) {
    if (values[field] !== undefined) msg[field] = values[field];
  }
  return `<!-- writer:handoff ${commentJson(msg)} -->`;
}

function isHandoffComment(v: unknown): v is HandoffComment {
  const c = v as HandoffComment;
  return (
    typeof v === "object" &&
    v !== null &&
    typeof c.from === "string" &&
    typeof c.to === "string" &&
    typeof c.epoch === "number" &&
    Number.isInteger(c.epoch) &&
    c.epoch >= 0 &&
    c.epoch <= 0xffffffff &&
    isDateMs(c.at) &&
    (c.source === "agent" || c.source === "replay") &&
    typeof c.summary === "string" &&
    (c.fromName == null || typeof c.fromName === "string") &&
    (c.reason == null || typeof c.reason === "string")
  );
}

/** A Writer call's arguments for the note: whole when they fit; else each text value capped in
 *  place, so the record keeps its fields and a reopened row shows them (ADR 2026-12-16). A value
 *  the row links (a path, a note: `spec`'s show kinds) is never cut, since a cut one would link
 *  elsewhere; `capToolInput` (no fields, so no link) when even the smallest cap leaves it over
 *  the budget. */
export function capWriterArgs(input: unknown, spec: WriterCommandSpec | undefined): unknown {
  const rec = input && typeof input === "object" && !Array.isArray(input) ? input : null;
  if (!rec) return capToolInput(input);
  if ((JSON.stringify(rec) ?? "").length <= MAX_TOOL_INPUT_CHARS) return rec;
  const links = new Set(spec?.params.filter((p) => LINK_SHOWS.has(p.show)).map((p) => p.name));
  for (const max of WRITER_FIELD_CAPS) {
    const capped = Object.fromEntries(
      Object.entries(rec).map(([k, v]) => [
        k,
        typeof v === "string" && !links.has(k) ? truncate(v, max) : v,
      ]),
    );
    if ((JSON.stringify(capped) ?? "").length <= MAX_TOOL_INPUT_CHARS) return capped;
  }
  return capToolInput(input);
}

export function capToolInput(input: unknown): unknown {
  const json = JSON.stringify(input);
  if (json === undefined || json.length <= MAX_TOOL_INPUT_CHARS) return input;
  return `${takeUtf16(json, MAX_TOOL_INPUT_CHARS - 1)}…`;
}

function serializeMessage(m: ChatNoteMessage): string {
  const msg: Record<string, unknown> = { id: m.id, at: m.at };
  if (m.reason) msg.reason = m.reason;
  if (m.steer) msg.steer = true;
  if (m.unsent) msg.unsent = true;
  const images = m.images ?? [];
  if (images.length > 0) msg.images = images;
  // the quoted selections ride in the message comment (the one comment every parser consumes);
  // a sibling comment would land in the Rust parser's message text
  const selections = (m.selections ?? [])
    .map(normalizeSelectionQuote)
    .filter((q): q is ChatNoteSelection => q !== null);
  const summaries = (m.summaries ?? [])
    .map(normalizeSummaryQuote)
    .filter((q): q is ChatNoteSummary => q !== null);
  if (selections.length > 0) msg.selections = selections;
  if (summaries.length > 0) msg.summaries = summaries;
  const blocks = [`## ${m.role} · ${headerTime(m.at)}\n<!-- writer:msg ${commentJson(msg)} -->`];
  if (images.length > 0) blocks.push(images.map((p) => embedLine(p, "")).join("\n"));
  const text = normalizeText(m.text);
  if (text) blocks.push(escapeText(text));
  if (m.context) {
    const one = trimNoteWs(m.context.replace(NOTE_WS_COLLAPSE, " "));
    if (one) blocks.push(`> context: ${one}`);
  }
  const tools = (m.tools ?? [])
    .map(normalizeToolEntry)
    .filter((t): t is ChatNoteTool => t !== null);
  if (tools.length > 0) blocks.push(`<!-- writer:tools ${commentJson(tools)} -->`);
  // always the last comment of a message (the Rust parser reads it first)
  const changes = m.changes ? normalizeTurnChangesSummary(m.changes) : undefined;
  if (changes && changes.files.length > 0)
    blocks.push(`<!-- writer:changes ${commentJson(changes)} -->`);
  return blocks.join("\n\n");
}

export function serializeChatNote(doc: ChatNoteDoc): string {
  const lines = fmLines(doc.meta);
  if (doc.extraFrontmatter) lines.push(doc.extraFrontmatter.replace(/\n+$/, ""));
  const parts: string[] = [];
  if (doc.trimmed > 0)
    parts.push(`<!-- writer:trimmed ${commentJson({ messages: doc.trimmed })} -->`);
  if (doc.sessionChanges && doc.sessionChanges.length > 0)
    parts.push(`<!-- writer:session-changes ${commentJson({ files: doc.sessionChanges })} -->`);
  for (const m of doc.messages) parts.push(serializeMessage(m));
  if (doc.handoff) parts.push(handoffCommentLine(doc.handoff));
  const head = `---\n${lines.join("\n")}\n---\n`;
  return parts.length > 0 ? `${head}\n${parts.join("\n\n")}\n` : head;
}

// ---------------------------------------------------------------------------------------------
// Parse

const FM_RE = /^---\n([\s\S]*?)\n---[ \t]*(?:\n|$)/;

function str(v: unknown): string | null {
  if (typeof v === "string") return trimNoteWs(v) === "" ? null : v;
  if (typeof v === "number") return Number.isSafeInteger(v) ? String(v) : null;
  return null;
}

/** A whole number in the JS-safe range (the Rust `whole_i64` rule): fractional or out-of-safe-range
 *  values are absent, on both twins. */
function wholeInt(v: unknown): number | null {
  return typeof v === "number" && Number.isSafeInteger(v) ? v : null;
}

/** A canonical 8-4-4-4-12 uuid (the Rust `is_valid_chat_id` rule). */
function isValidChatId(id: string): boolean {
  return /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/.test(id);
}

/** A whole non-negative JSON number in the JS-safe range (token counts in usage records). */
function wholeTokens(v: unknown): number | null {
  return typeof v === "number" && Number.isSafeInteger(v) && v >= 0 ? v : null;
}

export class ChatNoteError extends Error {}

function parseMeta(fm: Record<string, unknown>): ChatNoteMeta {
  const chatId = str(fm["writer-chat-id"]);
  if (!chatId) throw new ChatNoteError("not a chat note (no writer-chat-id)");
  const u = fm["writer-chat-usage"];
  // a usage record is accepted whole only: missing fields default to 0, a wrong-typed present
  // field rejects it (usage null), matching the Rust `NoteUsage` deserializer
  const usage = (() => {
    if (!u || typeof u !== "object" || Array.isArray(u) || Object.keys(u).length === 0) return null;
    const rec = u as Record<string, unknown>;
    const tokens = (v: unknown) => (v === undefined ? 0 : wholeTokens(v));
    const inputTokens = tokens(rec.inputTokens);
    const outputTokens = tokens(rec.outputTokens);
    const costUsd =
      rec.costUsd === undefined
        ? 0
        : typeof rec.costUsd === "number" && Number.isFinite(rec.costUsd)
          ? rec.costUsd
          : null;
    if (inputTokens === null || outputTokens === null || costUsd === null) return null;
    return { inputTokens, outputTokens, costUsd };
  })();
  const bool = (v: unknown) => v === true || (typeof v === "string" && v.toLowerCase() === "true");
  const rawModel = fm["writer-chat-model"];
  const modelDefault = rawModel === "";
  return {
    chatId,
    title: str(fm["writer-chat-title"]) ?? "New chat",
    titleRenamed: bool(fm["writer-chat-renamed"]),
    titleAuto: bool(fm["writer-chat-title-auto"]),
    backend: str(fm["writer-chat-backend"]),
    sessionId: str(fm["writer-chat-session-id"]),
    project: str(fm["writer-chat-project"]),
    projectPath: str(fm["writer-chat-project-path"]),
    cliVersion: str(fm["writer-chat-cli-version"]),
    model: str(rawModel),
    ...(modelDefault ? { modelDefault: true as const } : {}),
    createdAt: wholeInt(fm["writer-chat-created"]) ?? 0,
    updatedAt: wholeInt(fm["writer-chat-updated"]) ?? 0,
    turns: (() => {
      const t = wholeInt(fm["writer-chat-turns"]);
      return t === null ? 0 : Math.min(0xffffffff, Math.max(0, t));
    })(),
    pinned: bool(fm["writer-chat-pinned"]),
    archivedAt: wholeInt(fm["writer-chat-archived-at"]),
    usage,
    preview: str(fm["writer-chat-preview"]),
    ...optional({
      parentId: (() => {
        const parent = str(fm["writer-chat-parent"]);
        return parent !== null && isValidChatId(parent) ? parent : null;
      })(),
      branchMessage: str(fm["writer-chat-branch-message"]),
      branchedAt: wholeInt(fm["writer-chat-branched-at"]),
    }),
    // the owner keys are omitted from the parsed JSON when absent, like the wire `Option`s
    ...optional({
      owner: str(fm["writer-chat-owner"]),
      ownerEpoch: (() => {
        const epoch = wholeInt(fm["writer-chat-owner-epoch"]);
        return epoch !== null && epoch >= 1 && epoch <= 0xffffffff ? epoch : null;
      })(),
      ownerAt: wholeInt(fm["writer-chat-owner-at"]),
    }),
  } as ChatNoteMeta;
}

/** The entries that have a value: a chat that was not branched has no such keys (the golden
 *  JSON of the Rust store omits them too). */
function optional<T extends Record<string, string | number | null>>(entries: T) {
  return Object.fromEntries(Object.entries(entries).filter(([, v]) => v !== null)) as {
    [K in keyof T]?: Exclude<T[K], null>;
  };
}

function payload(line: string, name: string): string | null {
  const prefix = `<!-- writer:${name} `;
  if (!line.startsWith(prefix)) return null;
  const rest = trimNoteWs(line);
  return rest.endsWith("-->") ? trimNoteWs(rest.slice(prefix.length, -3)) : null;
}

function jsonOr<T>(s: string | null): T | null {
  if (s === null) return null;
  try {
    return JSON.parse(s) as T;
  } catch {
    return null;
  }
}

function trimEdges(lines: string[]): string[] {
  let a = 0;
  let b = lines.length;
  while (a < b && NOTE_WS_BLANK.test(lines[a])) a++;
  while (b > a && NOTE_WS_BLANK.test(lines[b - 1])) b--;
  return lines.slice(a, b);
}

const TOOL_OUTCOMES: ReadonlySet<string> = new Set(["ok", "error", "rejected"]);
const SUBAGENT_STATUSES: ReadonlySet<string> = new Set([
  "running",
  "completed",
  "failed",
  "stopped",
  "interrupted",
]);
const QUESTION_RESOLUTIONS: ReadonlySet<string> = new Set(["answered", "skipped", "cancelled"]);
const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v);
const isOptString = (v: unknown) => v === undefined || v === null || typeof v === "string";
const hasOnlyKeys = (v: Record<string, unknown>, allowed: readonly string[]) =>
  Object.keys(v).every((k) => allowed.includes(k));

/** A hand-edited `writer:tools` entry is kept only when the Rust `Tool` deserializer accepts it
 *  (same field types, unknown keys ignored; each malformed entry is skipped on both sides). */
function isSubResume(v: unknown): boolean {
  if (!isRecord(v)) return false;
  if (!hasOnlyKeys(v, ["at", "summary", "interrupted"])) return false;
  if (!(typeof v.at === "number" && Number.isInteger(v.at) && v.at >= 0 && v.at <= 0xffffffff))
    return false;
  if (!isOptString(v.summary)) return false;
  if ("interrupted" in v && typeof v.interrupted !== "boolean") return false;
  return true;
}

function isSubagentNote(v: unknown): boolean {
  if (!isRecord(v)) return false;
  if (
    !hasOnlyKeys(v, [
      "role",
      "name",
      "model",
      "ranOn",
      "status",
      "summary",
      "interrupted",
      "resumes",
    ])
  )
    return false;
  if ("role" in v && !isOptString(v.role)) return false;
  if ("name" in v && typeof v.name !== "string") return false;
  if ("model" in v && !isOptString(v.model)) return false;
  if ("ranOn" in v && !isOptString(v.ranOn)) return false;
  if (
    "status" in v &&
    v.status !== null &&
    (typeof v.status !== "string" || !SUBAGENT_STATUSES.has(v.status))
  )
    return false;
  if ("summary" in v && !isOptString(v.summary)) return false;
  if ("interrupted" in v && typeof v.interrupted !== "boolean") return false;
  if ("resumes" in v && !(Array.isArray(v.resumes) && v.resumes.every(isSubResume))) return false;
  return true;
}

function isAsk(v: unknown): boolean {
  if (!isRecord(v)) return false;
  if (!hasOnlyKeys(v, ["status", "answers"])) return false;
  if (typeof v.status !== "string" || !QUESTION_RESOLUTIONS.has(v.status)) return false;
  if (!(
    Array.isArray(v.answers) &&
    v.answers.every(
      (a) =>
        isRecord(a) &&
        hasOnlyKeys(a, ["question", "answers"]) &&
        typeof a.question === "string" &&
        Array.isArray(a.answers) &&
        a.answers.every((x) => typeof x === "string"),
    )
  ))
    return false;
  return true;
}

function isWriterCommandNote(v: unknown): boolean {
  if (!isRecord(v)) return false;
  if (!hasOnlyKeys(v, ["command", "input", "streamed", "vault"])) return false;
  if (typeof v.command !== "string") return false;
  if (!("input" in v)) return false;
  if (!(Array.isArray(v.streamed) && v.streamed.every((s) => typeof s === "string"))) return false;
  if ("vault" in v && !isOptString(v.vault)) return false;
  return true;
}

function isToolEntry(v: unknown): v is ChatNoteTool {
  if (!isRecord(v)) return false;
  if (
    !hasOnlyKeys(v, [
      "id",
      "tool",
      "input",
      "outcome",
      "parent",
      "foreign",
      "sub",
      "writerCommand",
      "ask",
    ])
  )
    return false;
  if ("id" in v && typeof v.id !== "string") return false;
  if ("tool" in v && typeof v.tool !== "string") return false;
  if ("outcome" in v && (typeof v.outcome !== "string" || !TOOL_OUTCOMES.has(v.outcome)))
    return false;
  if ("parent" in v && !isOptString(v.parent)) return false;
  if ("foreign" in v && typeof v.foreign !== "boolean") return false;
  if ("sub" in v && v.sub !== null && v.sub !== undefined && !isSubagentNote(v.sub)) return false;
  if (
    "writerCommand" in v &&
    v.writerCommand !== null &&
    v.writerCommand !== undefined &&
    !isWriterCommandNote(v.writerCommand)
  )
    return false;
  if ("ask" in v && v.ask !== null && v.ask !== undefined && !isAsk(v.ask)) return false;
  return true;
}

const CHANGE_STATUSES: ReadonlySet<string> = new Set(["added", "modified", "deleted", "renamed"]);
const CHANGE_ORIGINS: ReadonlySet<string> = new Set(["edit", "command", "before-unknown"]);

/** One file of the changes list: the shared fields and types, canonical key order and omitted
 *  defaults like the Rust `FileChangeSummary` serializer; a malformed entry is dropped. */
function normalizeFileChangeSummary(v: unknown): FileChangeSummary | null {
  if (!isRecord(v)) return null;
  if (typeof v.path !== "string") return null;
  if (typeof v.status !== "string" || !CHANGE_STATUSES.has(v.status)) return null;
  if (!isU32(v.added) || !isU32(v.removed)) return null;
  if ("oldPath" in v && !isOptString(v.oldPath)) return null;
  if ("noDiff" in v && typeof v.noDiff !== "boolean") return null;
  if ("beforeKnown" in v && typeof v.beforeKnown !== "boolean") return null;
  if ("origin" in v && (typeof v.origin !== "string" || !CHANGE_ORIGINS.has(v.origin))) return null;
  if ("by" in v && !isOptString(v.by)) return null;
  if ("byCall" in v && !isOptString(v.byCall)) return null;
  const out: FileChangeSummary = {
    path: v.path,
    status: v.status as FileChangeSummary["status"],
    added: v.added,
    removed: v.removed,
  };
  if (typeof v.oldPath === "string") out.oldPath = v.oldPath;
  if (v.noDiff === true) out.noDiff = true;
  if (v.beforeKnown === true) out.beforeKnown = true;
  if (typeof v.origin === "string" && v.origin !== "edit")
    out.origin = v.origin as NonNullable<FileChangeSummary["origin"]>;
  if (typeof v.by === "string") out.by = v.by;
  if (typeof v.byCall === "string") out.byCall = v.byCall;
  return out;
}

/** A `writer:changes` payload in the canonical typed shape (Rust `TurnChangesSummary` field order
 *  `turnId`, `files`, `bash`, explicit defaults dropped, malformed file entries skipped one by
 *  one). */
function normalizeTurnChangesSummary(v: unknown): TurnChangesSummary | undefined {
  if (!isRecord(v)) return undefined;
  if (typeof v.turnId !== "string") return undefined;
  if (!Array.isArray(v.files)) return undefined;
  if (v.bash !== undefined && typeof v.bash !== "boolean") return undefined;
  const files: FileChangeSummary[] = [];
  for (const entry of v.files) {
    const normalized = normalizeFileChangeSummary(entry);
    if (normalized) files.push(normalized);
  }
  const out: TurnChangesSummary = { turnId: v.turnId, files };
  if (v.bash === true) out.bash = true;
  return out;
}

/** A selection quote in the canonical typed shape (Rust `SelectionQuote` order and fields; extra
 *  keys dropped, malformed entries skipped). */
function normalizeSelectionQuote(v: unknown): ChatNoteSelection | null {
  if (!isRecord(v)) return null;
  if (typeof v.path !== "string" || v.path === "") return null;
  if (!isU32(v.from) || !isU32(v.to)) return null;
  if (typeof v.text !== "string") return null;
  return { path: v.path, from: v.from, to: v.to, text: v.text };
}

/** A branch summary quote in the canonical typed shape (Rust `SummaryQuote` order and fields). */
function normalizeSummaryQuote(v: unknown): ChatNoteSummary | null {
  if (!isRecord(v)) return null;
  if (
    typeof v.chatId !== "string" ||
    typeof v.title !== "string" ||
    typeof v.text !== "string" ||
    typeof v.replay !== "boolean"
  )
    return null;
  return { chatId: v.chatId, title: v.title, text: v.text, replay: v.replay };
}

/** A tool entry with its nested `writerCommand`/`ask` in canonical shape (null/default fields
 *  dropped, canonical key order) like the Rust serializers, the rest of the entry verbatim. */
function normalizeToolEntry(v: unknown): ChatNoteTool | null {
  if (!isToolEntry(v)) return null;
  const out: ChatNoteTool = { ...v };
  if ("input" in v) out.input = canonicalizeJson(v.input);
  if (v.writerCommand !== null && v.writerCommand !== undefined) {
    const w = v.writerCommand;
    out.writerCommand = {
      command: w.command,
      input: canonicalizeJson(w.input),
      streamed: w.streamed,
    };
    if (typeof w.vault === "string") out.writerCommand.vault = w.vault;
  }
  if (v.ask !== null && v.ask !== undefined) {
    out.ask = {
      status: v.ask.status,
      answers: v.ask.answers.map((a): QuestionAnswer => ({
        question: a.question,
        answers: a.answers,
      })),
    };
  }
  return out;
}

function parseSection(index: number, role: "user" | "assistant", when: string, raw: string[]) {
  let rest = trimEdges(raw);
  let id = `m${index + 1}`;
  let at = parseHeaderTime(when);
  let reason: TurnFinishReason | undefined;
  let images: string[] | undefined;
  let selections: ChatNoteSelection[] | undefined;
  let summaries: ChatNoteSummary[] | undefined;
  let steer = false;
  let unsent = false;
  const msg = rest.length > 0 ? jsonOr<Record<string, unknown>>(payload(rest[0], "msg")) : null;
  if (rest.length > 0 && payload(rest[0], "msg") !== null) {
    if (msg) {
      if (typeof msg.id === "string") id = msg.id;
      if (isDateMs(msg.at)) at = msg.at;
      if (typeof msg.reason === "string" && TURN_FINISH_REASONS.has(msg.reason))
        reason = msg.reason as TurnFinishReason;
      steer = msg.steer === true;
      unsent = msg.unsent === true;
      if (Array.isArray(msg.images)) {
        const paths = msg.images.filter((p): p is string => typeof p === "string");
        if (paths.length > 0) images = paths;
      }
      // the quoted selections the message carried (Writer-owned; only entries of the shape
      // written are read — the note is a file a person can edit)
      if (Array.isArray(msg.selections)) {
        const quotes = msg.selections
          .map(normalizeSelectionQuote)
          .filter((q): q is ChatNoteSelection => q !== null);
        if (quotes.length > 0) selections = quotes;
      }
      if (Array.isArray(msg.summaries)) {
        const found = msg.summaries
          .map(normalizeSummaryQuote)
          .filter((q): q is ChatNoteSummary => q !== null);
        if (found.length > 0) summaries = found;
      }
    }
    rest = trimEdges(rest.slice(1));
    // one embed line per image comes first; the message comment lists the paths (authoritative)
    if (images) {
      let embeds = 0;
      while (embeds < images.length && rest[embeds]?.startsWith("![")) embeds++;
      rest = trimEdges(rest.slice(embeds));
    }
  }
  let changes: TurnChangesSummary | undefined;
  if (rest.length > 0) {
    const p = payload(rest[rest.length - 1], "changes");
    if (p !== null) {
      changes = normalizeTurnChangesSummary(jsonOr<unknown>(p));
      rest = trimEdges(rest.slice(0, -1));
    }
  }
  let tools: ChatNoteTool[] | undefined;
  if (rest.length > 0) {
    const p = payload(rest[rest.length - 1], "tools");
    if (p !== null) {
      const raw = jsonOr<unknown>(p);
      if (Array.isArray(raw))
        tools = raw.map(normalizeToolEntry).filter((t): t is ChatNoteTool => t !== null);
      rest = trimEdges(rest.slice(0, -1));
    }
  }
  let context: string | undefined;
  if (rest.length > 0 && rest[rest.length - 1].startsWith("> context: ")) {
    context = trimNoteWs(rest[rest.length - 1].slice("> context: ".length));
    rest = trimEdges(rest.slice(0, -1));
  }
  const message: ChatNoteMessage = { role, id, at, text: rest.map(unescapeLine).join("\n") };
  if (reason) message.reason = reason;
  if (context !== undefined) message.context = context;
  if (images) message.images = images;
  if (selections) message.selections = selections;
  if (summaries) message.summaries = summaries;
  if (steer) message.steer = true;
  if (unsent) message.unsent = true;
  if (tools) message.tools = tools;
  if (changes) message.changes = changes;
  return message;
}

const isU32 = (v: unknown): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= 0xffffffff;

/** The `TurnFinishReason` union (`bindings.ts`, generated from `events.rs`): an unknown reason in
 *  a hand-edited note is dropped, matching the Rust parser. */
const TURN_FINISH_REASONS: ReadonlySet<string> = new Set([
  "completed",
  "interrupted",
  "error",
  "max-turns",
  "budget",
]);

export function parseBody(body: string): {
  trimmed: number;
  sessionChanges?: FileChangeSummary[];
  messages: ChatNoteMessage[];
  handoff?: HandoffComment;
} {
  // a handoff comment line anywhere in the body is never message text; the last valid one wins
  let handoff: HandoffComment | undefined;
  const lines: string[] = [];
  for (const raw of body.replace(/\r\n/g, "\n").split("\n")) {
    // the marker must sit at column 0: an indented line is ordinary message text
    if (raw.startsWith("<!-- writer:handoff")) {
      const parsed = jsonOr<HandoffComment>(payload(raw, "handoff"));
      if (parsed && isHandoffComment(parsed)) handoff = sanitizeHandoff(parsed);
      continue;
    }
    lines.push(raw);
  }
  let trimmed = 0;
  let sessionChanges: FileChangeSummary[] | undefined;
  const sections: { role: "user" | "assistant"; when: string; lines: string[] }[] = [];
  for (const line of lines) {
    const h = /^## (user|assistant) ·(.*)$/.exec(line);
    if (h) {
      sections.push({ role: h[1] as "user" | "assistant", when: trimNoteWs(h[2]), lines: [] });
    } else if (sections.length > 0) {
      sections[sections.length - 1].lines.push(line);
    } else {
      const tp = payload(line, "trimmed");
      if (tp !== null) {
        let parsed: unknown;
        let ok = true;
        try {
          parsed = JSON.parse(tp);
        } catch {
          ok = false;
        }
        if (ok) {
          const rec =
            typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)
              ? (parsed as { messages?: unknown })
              : null;
          const n = rec?.messages;
          // a hand-edited count is accepted only as a non-negative u32 integer, else 0
          trimmed = isU32(n) ? n : 0;
        }
      }
      const c = jsonOr<unknown>(payload(line, "session-changes"));
      if (isRecord(c) && Array.isArray(c.files)) {
        sessionChanges = c.files
          .map(normalizeFileChangeSummary)
          .filter((f): f is FileChangeSummary => f !== null);
      }
    }
  }
  return {
    trimmed,
    ...(sessionChanges ? { sessionChanges } : {}),
    ...(handoff ? { handoff } : {}),
    messages: sections.map((s, i) => parseSection(i, s.role, s.when, s.lines)),
  };
}

export function parseChatNote(text: string): ChatNoteDoc {
  const normalized = text.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
  const m = FM_RE.exec(normalized);
  if (!m) throw new ChatNoteError("a chat note needs frontmatter");
  let fm: unknown;
  try {
    fm = parseYaml(m[1]);
  } catch (e) {
    throw new ChatNoteError(`frontmatter is not valid YAML: ${String(e)}`);
  }
  if (!fm || typeof fm !== "object" || Array.isArray(fm)) {
    throw new ChatNoteError("frontmatter is not a mapping");
  }
  const meta = parseMeta(fm as Record<string, unknown>);
  const extra = splitBlocks(m[1])
    .filter((b) => !isOurs(b.key))
    .map((b) => b.raw)
    .join("\n");
  const { trimmed, sessionChanges, handoff, messages } = parseBody(normalized.slice(m[0].length));
  return {
    meta,
    messages,
    trimmed,
    ...(sessionChanges ? { sessionChanges } : {}),
    ...(handoff ? { handoff } : {}),
    extraFrontmatter: extra,
  };
}

// ---------------------------------------------------------------------------------------------
// Building messages

/** One line for the note's `> context:` quote: what was attached, never contents. */
export function contextLine(refs: readonly ContextRef[]): string {
  const items: string[] = [];
  let sources = 0;
  const link = (p: string) => `[[${p.replace(/\.md$/i, "")}]]`;
  for (const r of refs) {
    switch (r.kind) {
      case "active-note":
      case "note":
        items.push(link(r.path));
        break;
      case "selection":
        items.push(`selection of ${link(r.path)} (lines ${r.fromLine}-${r.toLine})`);
        break;
      case "folder":
        items.push(`${r.path}/`);
        break;
      case "branch-summary": // named, never quoted here (the quote is the message's `summaries`)
        items.push(
          `${r.replay ? "replay" : "summary"} of ${trimNoteWs(r.title.replace(/[,[\]\n]+/g, " "))}`,
        );
        break;
      case "tag":
        items.push(r.tag.startsWith("#") ? r.tag : `#${r.tag}`);
        break;
      case "property":
        items.push(r.value === null ? `property ${r.name}` : `${r.name}: ${r.value}`);
        break;
      case "image": // shown as thumbnails (the message's images), not named here
      case "document": // a PDF is listed with the message's files, not named here
      case "project-instructions":
        break;
      case "project-source":
        sources++;
        break;
    }
  }
  if (sources > 0) items.push(`project sources (${sources})`);
  return items.join(", ");
}

/** The longest prefix with at most `max` UTF-16 units, never splitting a code point (mirror of
 *  Rust `take_utf16`). */
export function takeUtf16(text: string, max: number): string {
  let units = 0;
  let out = "";
  for (const ch of text) {
    if (units + ch.length > max) break;
    out += ch;
    units += ch.length;
  }
  return out;
}

export function previewOf(text: string): string {
  const one = trimNoteWs(stripQuotes(text).replace(NOTE_WS_COLLAPSE, " "));
  return one.length > 160 ? `${takeUtf16(one, 159)}…` : one;
}

/** Who chose the title (twin of Rust `ChatMeta::title_source`): a rename always wins. */
export function titleSourceOf(meta: Pick<ChatNoteMeta, "titleRenamed" | "titleAuto">): TitleSource {
  return meta.titleRenamed ? "user" : meta.titleAuto ? "auto" : "none";
}

/** Default title: the first user message cut to 60 characters (spec section 9). */
export function titleFromMessage(text: string): string {
  const one = previewOf(text);
  return one.length > 60 ? `${trimNoteWs(takeUtf16(one, 59))}…` : one || "New chat";
}

export type AssistantFold = {
  text: string;
  tools: ChatNoteTool[];
  reason: TurnFinishReason | undefined;
  usage: { inputTokens: number; outputTokens: number; costUsd: number };
};

/** Fold the events of one turn into the assistant message of the note: the final text of each
 *  block (a `text` event replaces its deltas), the tool trail and how the turn ended. */
export function foldAssistantEvents(
  events: readonly AgentEvent[],
  /** The messages the note holds already: a run's calls before this turn count for a resume. */
  written: readonly ChatNoteMessage[] = [],
): AssistantFold {
  const blocks = new Map<string, string>();
  const tools = new Map<string, ChatNoteTool>();
  // messages a sub-agent made: its text belongs to its run, not to the assistant's answer
  const subMessages = new Set<string>();
  let reason: TurnFinishReason | undefined;
  const usage = { inputTokens: 0, outputTokens: 0, costUsd: 0 };
  for (const ev of events) {
    switch (ev.type) {
      case "subagent-message":
        subMessages.add(ev.messageId);
        break;
      case "text-delta": {
        if (subMessages.has(ev.messageId)) break;
        const k = `${ev.messageId}:${ev.blockIndex}`;
        blocks.set(k, (blocks.get(k) ?? "") + ev.text);
        break;
      }
      case "text":
        if (subMessages.has(ev.messageId)) break;
        blocks.set(`${ev.messageId}:${ev.blockIndex}`, ev.text);
        break;
      case "tool-call-started":
        tools.set(ev.toolCallId, {
          id: ev.toolCallId,
          tool: ev.tool,
          input: null,
          outcome: "rejected",
          ...(ev.parentToolCallId ? { parent: ev.parentToolCallId } : {}),
          ...(ev.foreign ? { foreign: true as const } : {}),
        });
        break;
      case "subagent-started": {
        const t = tools.get(ev.toolCallId);
        if (t) t.sub = { role: ev.role ?? null, name: ev.name, model: ev.model ?? null };
        break;
      }
      case "tool-call-input": {
        const t = tools.get(ev.toolCallId);
        if (!t) break;
        // a Writer tool's own input; a shell call's Writer arguments are its `writerCommand`
        const writer = writerCommandOf(t);
        t.input =
          writer !== undefined
            ? capWriterArgs(ev.input, writerCommandSpec(writer))
            : capToolInput(ev.input);
        if (ev.writerCommand) {
          const { command, input, streamed, vault } = ev.writerCommand;
          t.writerCommand = {
            command,
            input: capWriterArgs(input, writerCommandSpec(command)),
            streamed,
            ...(vault ? { vault } : {}),
          };
        }
        break;
      }
      case "tool-call-finished": {
        const t = tools.get(ev.toolCallId);
        if (t) t.outcome = ev.outcome;
        break;
      }
      case "subagent-status":
      case "subagent-model": {
        const t = tools.get(ev.toolCallId);
        if (t?.sub)
          applySubagentEvent(t.sub, ev, callsOfRun(written, [...tools.values()], ev.toolCallId));
        break;
      }
      case "question-resolved": {
        const t = ev.toolCallId ? tools.get(ev.toolCallId) : undefined;
        if (t) t.ask = { status: ev.resolution, answers: ev.answers ?? [] };
        break;
      }
      case "usage":
        if (ev.scope === "turn") {
          usage.inputTokens += ev.inputTokens;
          usage.outputTokens += ev.outputTokens;
          usage.costUsd += ev.costUsd ?? 0;
        }
        break;
      case "turn-finished":
        reason = ev.reason;
        break;
      default:
        break;
    }
  }
  return {
    text: [...blocks.values()].filter((t) => trimNoteWs(t) !== "").join("\n\n"),
    tools: [...tools.values()],
    reason,
    usage,
  };
}

// ---------------------------------------------------------------------------------------------
// Resume

const REPLAY_INTRO: string = handoffSpec.replayIntro;

const estTokens = (s: string) => Math.ceil(Array.from(s).length / 4);

/** What a branched chat started from: the summaries its first message carried, cut to
 *  `maxChars` in all (mirror of Rust `summary_preamble`, an ellipsis-free ` [cut]` tail). */
function summaryPreamble(messages: readonly ChatNoteMessage[], maxChars: number): string {
  const summaries = messages[0]?.summaries;
  if (!summaries || summaries.length === 0) return "";
  let out = "";
  for (const q of summaries) {
    out += `\n\n[This chat branched from "${q.title.replace(/"/g, "'")}"; ${
      q.replay ? "a replay of it" : "its summary"
    } follows.]\n${q.text}`;
  }
  if (Array.from(out).length > maxChars) {
    out = `${Array.from(out).slice(0, maxChars).join("")} [cut]`;
  }
  return out;
}

/** Capped replay of the note's text for a new CLI session; exact mirror of Rust
 *  `chat_store::replay_seed`/`replay_of` (unsent messages skipped, branch preamble kept, the
 *  non-unsent total in the omitted count). */
export function replaySeed(
  doc: Pick<ChatNoteDoc, "messages" | "meta">,
  maxTokens = DEFAULT_REPLAY_TOKENS,
): { text: string; turnsIncluded: number; turnsTotal: number; estimatedTokens: number } {
  const messages = doc.messages;
  const total = messages.filter((m) => !m.unsent).length;
  const perMessage = Math.max(200, Math.floor((maxTokens * 4) / 2));
  const origin = summaryPreamble(messages, Math.floor((maxTokens * 4 * 2) / 5));
  const budget = Math.max(0, maxTokens - (estTokens(REPLAY_INTRO) + estTokens(origin) + 20));
  const picked: string[] = [];
  let used = 0;
  for (const m of [...messages].reverse()) {
    // the files of a message are named under it, as the agent's process opens them
    const files = (m.images ?? []).map((path) => replayedLine(path, doc.meta.projectPath));
    if (m.unsent || (trimNoteWs(m.text) === "" && files.length === 0)) continue;
    const chars = Array.from(m.text);
    const body =
      chars.length > perMessage ? `${chars.slice(0, perMessage).join("")} [cut]` : m.text;
    const said = trimNoteWs(m.text) === "" ? files : [body, ...files];
    const entry = `${m.role === "user" ? "User" : "Assistant"}: ${said.join("\n")}`;
    const cost = estTokens(entry) + 2;
    if (used + cost > budget && picked.length > 0) break;
    used += cost;
    picked.push(entry);
  }
  picked.reverse();
  let text = REPLAY_INTRO;
  if (picked.length < total) {
    text += ` (${total - picked.length} earlier messages omitted.)`;
  }
  text += origin;
  for (const e of picked) text += `\n\n${e}`;
  return {
    text,
    turnsIncluded: picked.length,
    turnsTotal: total,
    estimatedTokens: estTokens(text),
  };
}

/** "Copy chat as markdown": the transcript only. */
export function transcriptMarkdown(doc: Pick<ChatNoteDoc, "messages">): string {
  return doc.messages.map((m) => `**${m.role}**\n\n${m.text}`).join("\n\n");
}
