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

/** The outcome in a tool's result text: the last marker line, or `null`. */
export function parseOutcome(text: string): Outcome | null {
  const line = text
    .split("\n")
    .reverse()
    .find((l) => l.startsWith(MARKER));
  if (!line) return null;
  try {
    const v: unknown = JSON.parse(line.slice(MARKER.length));
    return isOutcome(v) ? v : null;
  } catch {
    return null;
  }
}

/** The scope `skillsSetEnabled` takes for a skill of this place. */
export const scopeOf = (place: string): "vault" | "project" =>
  place === "vault" ? "vault" : "project";
