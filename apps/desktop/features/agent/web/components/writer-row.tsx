// The opened body of a Writer row (ADR 2026-12-16): a call of one of Writer's own commands, by
// tool or by shell, on any backend. Its arguments as labelled fields (one component per `show`
// kind of the registry, never one per command), its result (a run's sections, marker lines out
// with their facts in a footer), and a quiet Raw toggle with the exact input and output.
import { useMemo, useState, type ReactNode } from "react";
import type { ToolBlock } from "@features/agent/web/lib/transcript";
import { inputJson, type WriterParam, type WriterShow } from "@features/agent/web/lib/tool-kinds";
import { parseRunReport, type RunReport } from "@features/agent/web/lib/run-report";
import {
  givenFlags,
  withSuffix,
  shownParams,
  shownResult,
  type WriterCall,
} from "@features/agent/web/lib/writer-call";
import { CodeText } from "@/components/diff/code-text";
import { useAgentToolCardsVersion } from "@/lib/features/agent-tool-cards";
import { CodeBlock } from "./code-block";
import { noteLinkHandlers, vaultLinkHandlers } from "./agent-links";

/** A value longer than this, or on several lines, is a block, not an inline value. */
const INLINE_MAX = 120;

const asText = (v: unknown): string =>
  typeof v === "string" ? v : (JSON.stringify(v, null, 2) ?? String(v));

/** A JSON value given as text is decoded once (`skill_run`'s `args`), never shown escaped. */
function decoded(v: unknown): unknown {
  if (typeof v !== "string") return v;
  try {
    return JSON.parse(v);
  } catch {
    return v;
  }
}

function Text({ value, label }: { value: string; label: string }) {
  return value.length > INLINE_MAX || value.includes("\n") ? (
    <CodeBlock text={value} label={label} />
  ) : (
    <span className="break-words">{value}</span>
  );
}

function Items({ items, label }: { items: readonly string[]; label: string }) {
  return (
    <ul aria-label={label} className="space-y-0.5">
      {items.map((item, i) => (
        <li key={i} className="font-[var(--mono-font)] text-[12px] break-words">
          {item}
        </li>
      ))}
    </ul>
  );
}

/** `elsewhere`: the call names another vault (`vault=`), so a path is no link into this one. */
type FieldProps = { value: unknown; param: WriterParam; label: string; elsewhere: boolean };

/** A vault path or a note as a link into this vault (link activation), or as text when the call
 *  runs in another vault. */
function Link({
  value,
  param,
  elsewhere,
  handlers,
}: {
  value: string;
  param: WriterParam;
  elsewhere: boolean;
  handlers: typeof vaultLinkHandlers | typeof noteLinkHandlers;
}) {
  if (elsewhere) return <span className="break-all">{value}</span>;
  return (
    <button
      type="button"
      className="text-left break-all text-[var(--link-color)] hover:underline"
      {...handlers(withSuffix(value, param.suffixes))}
    >
      {value}
    </button>
  );
}

/** How each kind of value reads: the one table (`ParamSpec::show` in the registry). */
const FIELD: Record<WriterShow, (p: FieldProps) => ReactNode> = {
  text: ({ value, label }) => <Text value={asText(value)} label={label} />,
  query: ({ value, label }) => <Text value={asText(value)} label={label} />,
  path: ({ value, param, elsewhere }) => (
    <Link value={asText(value)} param={param} elsewhere={elsewhere} handlers={vaultLinkHandlers} />
  ),
  note: ({ value, param, elsewhere }) => (
    <Link value={asText(value)} param={param} elsewhere={elsewhere} handlers={noteLinkHandlers} />
  ),
  code: ({ value, param, label }) => (
    <CodeText
      text={asText(value)}
      fileName={`code.${param.extension ?? "txt"}`}
      label={label}
      className="max-h-64"
    />
  ),
  json: ({ value, label }) => {
    const v = decoded(value);
    if (Array.isArray(v) && v.every((x) => typeof x !== "object" || x === null))
      return <Items items={v.map(String)} label={label} />;
    if (typeof v === "string") return <Text value={v} label={label} />;
    return (
      <CodeText
        text={JSON.stringify(v, null, 2)}
        fileName="value.json"
        label={label}
        className="max-h-64"
      />
    );
  },
  list: ({ value, label }) => {
    const v = decoded(value);
    const items = Array.isArray(v)
      ? v.map(String)
      : asText(value)
          .split("\n")
          .map((l) => l.trim())
          .filter(Boolean);
    return <Items items={items} label={label} />;
  },
  "secret-name": ({ value, label }) => {
    const v = decoded(value);
    const names = Array.isArray(v)
      ? v.map(String)
      : asText(value)
          .split(/[\s,]+/)
          .filter(Boolean);
    return <Items items={names} label={label} />;
  },
};

function Arguments({ call }: { call: WriterCall }) {
  const params = shownParams(call);
  const flags = givenFlags(call);
  if (params.length === 0 && flags.length === 0 && call.vault === undefined) return null;
  return (
    <dl data-writer-args className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[12px]">
      {call.vault !== undefined && (
        <div data-writer-arg="vault" className="contents">
          <dt className="text-text-muted">vault</dt>
          <dd className="min-w-0 break-words text-text-secondary">{call.vault}</dd>
        </div>
      )}
      {params.map((p) => {
        const Field = FIELD[p.show] ?? FIELD.text;
        return (
          <div key={p.name} data-writer-arg={p.name} className="contents">
            <dt className="text-text-muted">{p.name}</dt>
            <dd className="min-w-0 text-text-secondary">
              <Field
                value={call.args[p.name]}
                param={p}
                label={p.name}
                elsewhere={call.vault !== undefined}
              />
            </dd>
          </div>
        );
      })}
      {flags.length > 0 && (
        <div data-writer-arg="flags" className="contents">
          <dt className="text-text-muted">flags</dt>
          <dd className="text-text-secondary">{flags.join(", ")}</dd>
        </div>
      )}
    </dl>
  );
}

function Section({ title, text }: { title: string; text: string | null }) {
  if (text === null || text === "") return null;
  return (
    <div data-run-section={title}>
      <p className="text-[11px] text-text-muted">{title}</p>
      <CodeBlock text={text} label={title} />
    </div>
  );
}

function RunSections({ report }: { report: RunReport }) {
  const ending = [report.status, report.time];
  if (report.installed) ending.push(`dependencies ${report.installed}`);
  return (
    <div data-run-report className="space-y-1.5">
      <p
        data-run-status
        className={`text-[12px] ${report.ok ? "text-text-muted" : "text-[var(--agent-error)]"}`}
      >
        {ending.join(" · ")}
      </p>
      {report.raise && <p className="text-[11px] text-text-muted">{report.raise}</p>}
      <Section title="Output" text={report.output} />
      <Section title="Errors" text={report.errors} />
      <Section title="Notes" text={report.extra} />
    </div>
  );
}

function Result({ block, call }: { block: ToolBlock; call: WriterCall }) {
  const command = call.spec.name;
  // a run that failed is a failed call whose text is still its report (`exit 1`, a timeout): it
  // reads as one; a refusal or a denial is no report and reads as its message (`parseRunReport`
  // gives `null`). A call the user rejected never ran.
  const isRun = block.status !== "rejected" && call.spec.report === true;
  // the transcript re-renders on every streamed event: read a result once per text, and again
  // once a feature's marker is switched on or off
  const cards = useAgentToolCardsVersion();
  // a cut result may have lost the app's marker, its last line, and kept one the script printed:
  // it is shown as it came, with no facts
  const shown = useMemo(
    () =>
      block.output === null
        ? null
        : block.truncated
          ? { text: block.output, facts: [] }
          : shownResult(block.output, command),
    [block.output, block.truncated, command, cards],
  );
  const report = useMemo(
    () => (shown && isRun ? parseRunReport(shown.text) : null),
    [shown, isRun],
  );
  if (!shown) return null;
  const { text, facts } = shown;
  return (
    <>
      {report ? (
        <RunSections report={report} />
      ) : (
        <CodeBlock text={text.trim() ? text : "(no output)"} label={`${call.spec.name} output`} />
      )}
      {block.truncated && <p className="text-[11px] text-text-muted">Output truncated</p>}
      {facts.length > 0 && (
        <p data-writer-facts className="text-[11px] text-text-muted">
          {facts.map((f) => `${f.label}: ${f.value}`).join(" · ")}
        </p>
      )}
    </>
  );
}

/** The opened Writer row. */
export function WriterCallBody({ block, call }: { block: ToolBlock; call: WriterCall }) {
  const [raw, setRaw] = useState(false);
  return (
    <div data-writer-call={call.spec.name} className="space-y-1.5">
      {raw ? (
        <div data-writer-raw className="space-y-1.5">
          <CodeBlock
            text={inputJson(block.input, block.inputText)}
            label={`${call.spec.name} raw input`}
          />
          {block.output !== null && (
            <CodeBlock text={block.output} label={`${call.spec.name} raw output`} />
          )}
        </div>
      ) : (
        <>
          <Arguments call={call} />
          <Result block={block} call={call} />
        </>
      )}
      <button
        type="button"
        aria-pressed={raw}
        onClick={() => setRaw((v) => !v)}
        className="text-[11px] text-text-muted hover:text-text-primary"
      >
        Raw
      </button>
    </div>
  );
}
