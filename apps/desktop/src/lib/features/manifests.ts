// Every built-in feature's `feature.json`, collected by glob: the facts the loader and the
// Features settings section read. A feature with no `web/index.ts` (a Rust-only one) is listed
// too. Core never imports a feature by name.
import type { FeatureManifest } from "./types";

const files = import.meta.glob<FeatureManifest>("@features/*/feature.json", {
  eager: true,
  import: "default",
});

/** Keyed by the manifest's path, so the loader can pair it with `web/index.ts` of the same folder. */
export const MANIFEST_BY_PATH: Readonly<Record<string, FeatureManifest>> = files;

/** All manifests, by name. */
export const FEATURE_MANIFESTS: readonly FeatureManifest[] = Object.values(files).sort((a, b) =>
  a.name.localeCompare(b.name),
);

/** Is this manifest desktop-visible? A `hostOnly` feature never loads, lists or contributes
 *  settings on the desktop even when its switch is on (SPECs/server-mode-spec.md 2.2). */
export function isDesktopManifest(manifest: Pick<FeatureManifest, "hostOnly">): boolean {
  return !manifest.hostOnly;
}

/** The manifests a desktop build sees: `hostOnly` features never load, list or contribute settings
 *  there even when their switch is on, and neither does a desktop-visible child of a `hostOnly`
 *  parent (the Rust twin is `HostKind::runs_feature`). The parent chain is resolved to a fixed
 *  point so a child listed before its parent is handled too (SPECs/server-mode-spec.md 2.2). */
export function desktopManifests<T extends Pick<FeatureManifest, "id" | "hostOnly" | "parent">>(
  manifests: readonly T[],
): T[] {
  let kept = manifests.filter(isDesktopManifest);
  let changed = true;
  while (changed) {
    const keptIds = new Set(kept.map((m) => m.id));
    const next = kept.filter(
      (m) => !m.parent || !manifests.some((p) => p.id === m.parent) || keptIds.has(m.parent),
    );
    changed = next.length !== kept.length;
    kept = next;
  }
  return kept;
}

/** The one desktop-visible manifest list: what the settings schema, the generated Settings pages
 *  and Settings > Features read. */
export const DESKTOP_MANIFESTS: readonly FeatureManifest[] = desktopManifests(FEATURE_MANIFESTS);

export const enabledKey = (id: string) => `features.${id}.enabled`;

/** Does the feature have a Rust half (commands, events, hooks, or commands the app registers and
 *  the feature gates)? Its web half registers only once Rust reports it started. */
export function hasRustHalf(manifest: Pick<FeatureManifest, "rust">): boolean {
  const r = manifest.rust;
  return (
    (r?.commands?.length ?? 0) > 0 ||
    (r?.events?.length ?? 0) > 0 ||
    (r?.hooks?.length ?? 0) > 0 ||
    (r?.gatedCommands?.length ?? 0) > 0
  );
}

type Switched = Pick<FeatureManifest, "id" | "enabledByDefault" | "parent">;

/** One feature's own switch: `features.<id>.enabled`, else the manifest's default. */
export function ownSwitch(
  manifest: Pick<FeatureManifest, "id" | "enabledByDefault">,
  settings: Record<string, unknown>,
): boolean {
  const v = settings[enabledKey(manifest.id)];
  return typeof v === "boolean" ? v : (manifest.enabledByDefault ?? true);
}

/** The parent's own switch (`true` without a parent, or one missing from `all`: the Rust contract
 *  test refuses such a manifest). */
export function parentSwitchOn(
  manifest: Switched,
  settings: Record<string, unknown>,
  all: readonly Switched[] = FEATURE_MANIFESTS,
): boolean {
  const parent = manifest.parent ? all.find((m) => m.id === manifest.parent) : undefined;
  return !parent || ownSwitch(parent, settings);
}

/** Is the feature switched on: its own switch and, for a nested feature (ADR 2026-12-02), its
 *  parent's. The web twin of Rust's `features::off_reason`; `all` is where the parent is looked up. */
export function isFeatureEnabled(
  manifest: Switched,
  settings: Record<string, unknown>,
  all: readonly Switched[] = FEATURE_MANIFESTS,
): boolean {
  return ownSwitch(manifest, settings) && parentSwitchOn(manifest, settings, all);
}

/** Is the feature off for this session (`isOff`: safe mode, repeated failures), or is its parent?
 *  A nested feature goes with its parent, like in Rust's `is_live`. */
export function isOffWithParent(
  manifest: Pick<FeatureManifest, "id" | "parent">,
  isOff: (id: string) => boolean,
): boolean {
  return isOff(manifest.id) || (!!manifest.parent && isOff(manifest.parent));
}

/** The one nesting order: each top-level item, then the items nested under it (`depth` 1). An item
 *  whose parent is not in `items` is dropped (the parent is off, failed or has no page), never
 *  shown at the top level. */
export function nestUnderParent<T>(
  items: readonly T[],
  idOf: (item: T) => string,
  parentOf: (item: T) => string | undefined,
): { item: T; depth: 0 | 1 }[] {
  return items
    .filter((i) => !parentOf(i))
    .flatMap((i) => [
      { item: i, depth: 0 as const },
      ...items.filter((c) => parentOf(c) === idOf(i)).map((c) => ({ item: c, depth: 1 as const })),
    ]);
}
