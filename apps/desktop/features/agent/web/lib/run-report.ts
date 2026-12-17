// A run's result text read into its sections for the Writer row (ADR 2026-12-16): how it ended,
// then "Output" (stdout) and "Errors" (stderr). The text's one writer is
// `pysandbox::Report::render` (Rust); the two are pinned by `shared/run-report-vectors.json`.
//
// The reader follows the renderer's fixed order from the first line and guesses nothing: a text
// that does not read exactly that way is not a run (`null`, shown as plain output). A script can
// print a header line itself; a header that appears twice cannot be told from the real one, so
// such a text is plain output too, every line of it shown. There is no "Vault changes" section: a
// script can print the renderer's `--- vault writes ---` block line for line, and no fact the app
// holds reaches the row to tell the two apart, so that block stays the text of the section it
// follows. Known limit (spec 3.4a): a `--- stderr ---` the script printed once on stdout, with no
// real stderr, is the very text of a real section and reads as one; it only relabels the
// script's own text, it claims nothing about the app.

export type RunReport = {
  /** "exit 0", "timed out after 30 s and was stopped", "stopped by the system (...)". */
  status: string;
  /** How a timed-out run is given longer ("a script that needs longer gets it from ..."), or that
   *  it had the most: the renderer's words after the status, `null` for any other ending. */
  raise: string | null;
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
};

const STATUS =
  /^(exit -?\d+|timed out after \d+ s and was stopped|stopped by the system \(memory or file-size limit\))(?:: (.+?))? \((\d+\.\d) s(?:, dependencies installed in (\d+\.\d) s)?\)$/;
const STDOUT = "--- stdout ---";
const STDERR = "--- stderr ---";
const NO_OUTPUT = "(no output)";

const joined = (lines: readonly string[]): string | null =>
  lines.length > 0 ? lines.join("\n") : null;

/** The sections of a run's result text, or `null` when it is not one. */
export function parseRunReport(text: string): RunReport | null {
  const lines = text.replace(/\n$/, "").split("\n");
  const m = STATUS.exec(lines[0] ?? "");
  // a status that carries words after it is a timed-out run's, nothing else's
  if (!m || lines.length < 2 || (m[2] !== undefined && !m[1]!.startsWith("timed out"))) return null;
  const at = (header: string): number | null => {
    const hits = lines.flatMap((l, i) => (l === header ? [i] : []));
    return hits.length === 0 ? null : hits.length === 1 ? hits[0]! : -1;
  };
  const out = at(STDOUT);
  const err = at(STDERR);
  // a header twice: a script printed it, and which one is real cannot be told
  if (out === -1 || err === -1) return null;
  let output: string | null = null;
  let errors: string | null = null;
  let extra: string | null = null;
  if (out === null && err === null) {
    if (lines[1] !== NO_OUTPUT) return null;
    extra = joined(lines.slice(2));
  } else {
    // the sections start right after the status, stdout before stderr
    const first = out ?? err!;
    if (first !== 1) return null;
    if (out !== null && err !== null && err < out) return null;
    if (out !== null) output = joined(lines.slice(out + 1, err ?? lines.length)) ?? "";
    if (err !== null) errors = joined(lines.slice(err + 1)) ?? "";
  }
  return {
    status: m[1]!,
    ok: m[1] === "exit 0",
    // the words after the status belong to a timed-out run only
    raise: m[1]!.startsWith("timed out") ? (m[2] ?? null) : null,
    time: `${m[3]!} s`,
    installed: m[4] ? `${m[4]} s` : null,
    output,
    errors,
    extra,
  };
}
