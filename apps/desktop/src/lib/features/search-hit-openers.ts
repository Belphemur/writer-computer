// How a search hit of a kind opens when it is not a file for the editor: a chat note opens in the
// agent pane, not as a text file. The search palette asks this registry by the hit's kind id, so
// it names no feature (docs/consolidation.md: registry over per-case branches). A kind that is
// `scoped` (found only when named) and has no opener while its feature is off is not openable.
import { OwnedRegistry } from "@/lib/owned-registry";
import type { SearchHitOpenerContribution } from "./types";

export type OwnedSearchHitOpener = SearchHitOpenerContribution & { owner: string };

export const searchHitOpenerContributions = new OwnedRegistry<OwnedSearchHitOpener>();

/** The opener a feature registered for hits of file kind `kind`, if its feature is on. */
export function findSearchHitOpener(kind: string): OwnedSearchHitOpener | undefined {
  return searchHitOpenerContributions.list().find((o) => o.kind === kind);
}
