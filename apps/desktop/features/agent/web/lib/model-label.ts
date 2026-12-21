/**
 * Short names for the model chip. The id the CLI reports (`claude-opus-5-5`) or the alias the
 * user picked (`opus`) becomes the name Claude's own list gives it (`Opus 5.5`); before that list
 * is known, or for a name it does not hold, the id is made readable (`prettyModelId`). The list is
 * the one of the chat's own backend (`backendId`).
 */
import { knownBackendModels } from "@/lib/features/agent-backends";
import { aliasCovers, modelOfId } from "./live-models";
import { DEFAULT_MODEL_ID } from "./model-ids";

import { prettyModelId } from "@/lib/model-name";

export { prettyModelId };

export function shortModelName(id: string | null | undefined, backendId: string): string {
  if (!id || id === DEFAULT_MODEL_ID) return "Default";
  const listed = modelOfId(knownBackendModels(backendId), id)?.label;
  // before the list is known an alias is only its family's name (`opus`)
  return listed ?? (/^[a-z]+$/.test(id) ? id[0]!.toUpperCase() + id.slice(1) : prettyModelId(id));
}

/** Does what the CLI reported match what was asked for? An alias matches the model it resolves to
 *  (Claude's list says which). With no list known there is nothing to compare, so no mismatch is
 *  claimed. */
export function reportedMatches(
  requested: string | null,
  reported: string | null,
  backendId: string,
): boolean {
  if (!requested || !reported) return true; // default: whatever the CLI picked is right
  const known = knownBackendModels(backendId);
  return known.length === 0 || aliasCovers(known, requested, reported);
}
