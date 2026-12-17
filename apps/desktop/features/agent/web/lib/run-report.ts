// A run's result text read into its sections for the Writer row (ADR 2026-12-16): how it ended,
// then "Output" (stdout), "Errors" (stderr) and "Vault changes". The text's one writer is
// `pysandbox::Report::render` (Rust); the two are pinned by `shared/run-report-vectors.json`.
//
// The reader follows the renderer's fixed order from the first line and guesses nothing: a text
// that does not read exactly that way is not a run (`null`, shown as plain output). A script can
// print a header line itself; a header that appears twice cannot be told from the real one, so
// such a text is plain output too, every line of it shown. A "Vault changes" section is one only
// when every line has a shape `WriteReport::render` writes (`vaultWrites` in the vectors), else
// its header is the script's text. Known limit (spec 3.4a): a `--- stderr ---` the script printed
// once on stdout, with no real stderr, is the very text of a real section and reads as one.

import vectors from "@shared/run-report-vectors.json";

export type RunReport = {
  /** "exit 0", "timed out after 30 s and was stopped", "stopped by the system (...)". */
  status: string;
  /** It exited 0. */
  ok: boolean;
  /** "0.9 s". */
  time: string;
  /** "2.0 s" when this run installed its dependencies. */
  installed: string | null;
  output: string | null;
  errors: string | null;
  /** What follows the status when the run printed nothing (a hint, notes). */
  extra: string | null;
  vaultChanges: string | null;
};

const STATUS =
  /^(exit -?\d+|timed out after \d+ s and was stopped|stopped by the system \(memory or file-size limit\)) \((\d+\.\d) s(?:, dependencies installed in (\d+\.\d) s)?\)$/;
const STDOUT = "--- stdout ---";
const STDERR = "--- stderr ---";
const WRITES = "--- vault writes ---";
const NO_OUTPUT = "(no output)";
const SHAPES = vectors.vaultWrites;

/** Every line is one `WriteReport::render` writes: a reason nothing was written first, then entries. */
function isVaultWrites(lines: readonly string[]): boolean {
  if (lines.length === 0) return false;
  return lines.every(
    (line, i) =>
      SHAPES.prefixes.some((p) => line.startsWith(p)) ||
      SHAPES.exact.includes(line) ||
      (i === 0 && SHAPES.nothing.some((m) => line.includes(m))),
  );
}

const joined = (lines: readonly string[]): string | null =>
  lines.length > 0 ? lines.join("\n") : null;

/** The sections of a run's result text, or `null` when it is not one. */
export function parseRunReport(text: string): RunReport | null {
  const lines = text.replace(/\n$/, "").split("\n");
  const m = STATUS.exec(lines[0] ?? "");
  if (!m || lines.length < 2) return null;
  const at = (header: string): number | null => {
    const hits = lines.flatMap((l, i) => (l === header ? [i] : []));
    return hits.length === 0 ? null : hits.length === 1 ? hits[0]! : -1;
  };
  const out = at(STDOUT);
  const err = at(STDERR);
  const found = at(WRITES);
  // a header twice: a script printed it, and which one is real cannot be told
  if (out === -1 || err === -1 || found === -1) return null;
  // a writes header whose lines are not the renderer's is the script's own text
  const writes = found !== null && isVaultWrites(lines.slice(found + 1)) ? found : null;
  const end = writes ?? lines.length;
  let output: string | null = null;
  let errors: string | null = null;
  let extra: string | null = null;
  if (out === null && err === null) {
    if (lines[1] !== NO_OUTPUT) return null;
    extra = joined(lines.slice(2, end));
  } else {
    // the sections start right after the status, stdout before stderr, all before the writes
    const first = out ?? err!;
    if (first !== 1) return null;
    if (out !== null && err !== null && err < out) return null;
    if (writes !== null && Math.max(out ?? 0, err ?? 0) > writes) return null;
    if (out !== null) output = joined(lines.slice(out + 1, err ?? end)) ?? "";
    if (err !== null) errors = joined(lines.slice(err + 1, end)) ?? "";
  }
  return {
    status: m[1]!,
    ok: m[1] === "exit 0",
    time: `${m[2]!} s`,
    installed: m[3] ? `${m[3]} s` : null,
    output,
    errors,
    extra,
    vaultChanges: writes === null ? null : joined(lines.slice(writes + 1)),
  };
}
