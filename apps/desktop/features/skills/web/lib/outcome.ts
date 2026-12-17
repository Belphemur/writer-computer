// What a skill tool answered, read from the marker line its result text ends with (Rust:
// `rust/outcome.rs`). The card needs the facts (the folder, the review id) and reads them here
// from structured data, never from the prose; both ends are pinned by
// `shared/skill-outcome-vectors.json`.
export interface Outcome {
  status: "written" | "review" | "ran";
  /** `skill_create`, `skill_update` or `skill_run`. */
  tool: string;
  name: string;
  /** `vault`, or the project's folder. */
  place: string;
  /** The skill's folder, vault-relative. */
  folder?: string;
  files?: string[];
  secrets?: string[];
  hints?: string[];
  /** A run: the vault files it may read. */
  reads?: string[];
  reviewId?: string;
  update?: boolean;
}

const MARKER = "writer-skill ";
const STATUSES = new Set(["written", "review", "ran"]);

function isOutcome(v: unknown): v is Outcome {
  if (!v || typeof v !== "object") return false;
  const o = v as Record<string, unknown>;
  return (
    typeof o.status === "string" &&
    STATUSES.has(o.status) &&
    typeof o.tool === "string" &&
    typeof o.name === "string" &&
    typeof o.place === "string"
  );
}

/** The outcome a marker line holds, or `null` when it holds none. */
function outcomeOfLine(line: string): Outcome | null {
  if (!line.startsWith(MARKER)) return null;
  try {
    const v: unknown = JSON.parse(line.slice(MARKER.length));
    return isOutcome(v) ? v : null;
  } catch {
    return null;
  }
}

/** The index of the marker line among `lines`: the last line that starts like one, when it holds
 *  an outcome (`rust/outcome.rs` reads it the same way); `-1` otherwise. The one position rule. */
export function outcomeLineOf(lines: readonly string[]): number {
  for (let i = lines.length - 1; i >= 0; i--) {
    if (lines[i]!.startsWith(MARKER)) return outcomeOfLine(lines[i]!) ? i : -1;
  }
  return -1;
}

/** The outcome in a tool's result text: the last marker line, or `null`. */
export function parseOutcome(text: string): Outcome | null {
  const lines = text.split("\n");
  const at = outcomeLineOf(lines);
  return at < 0 ? null : outcomeOfLine(lines[at]!);
}

/** What the marker line adds to a Writer row's footer: where the skill is, the files and the
 *  secrets by name (never a value: the marker holds none). */
export function outcomeFacts(line: string): { label: string; value: string }[] {
  const o = outcomeOfLine(line);
  if (!o) return [];
  return [
    { label: "Place", value: o.place },
    ...(o.files?.length ? [{ label: "Files", value: o.files.join(", ") }] : []),
    ...(o.secrets?.length ? [{ label: "Secrets", value: o.secrets.join(", ") }] : []),
  ];
}

/** The scope `skillsSetEnabled` takes for a skill of this place. */
export const scopeOf = (place: string): "vault" | "project" =>
  place === "vault" ? "vault" : "project";
