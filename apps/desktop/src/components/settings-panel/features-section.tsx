import { useFeatureHealth } from "@/stores/feature-health-store";
import { useAllSettings, useSetSetting } from "@/hooks/use-settings";
import {
  DESKTOP_MANIFESTS,
  desktopManifests,
  enabledKey,
  nestUnderParent,
  ownSwitch,
  parentSwitchOn,
} from "@/lib/features/manifests";
import type { FeatureManifest } from "@/lib/features/types";
import { BooleanControl } from "./setting-control";

function FeatureRow({ manifest, depth }: { manifest: FeatureManifest; depth: 0 | 1 }) {
  const settings = useAllSettings();
  const setSetting = useSetSetting();
  const failure = useFeatureHealth((s) => s.failures[manifest.id]);
  const sessionOff = useFeatureHealth((s) => s.sessionOff[manifest.id] === true);
  const crash = useFeatureHealth((s) => s.crashDisabled.find((c) => c.id === manifest.id));
  const clear = useFeatureHealth((s) => s.clear);
  // its own switch: a nested feature whose parent is off is not listed at all
  const enabled = ownSwitch(manifest, settings);
  // "Turn back on": the setting a crash turned off (the narrowest one) is set again, and the
  // session failure state is cleared, so Rust starts the feature again at once and the web half follows.
  const turnBackOn = () => {
    clear(manifest.id);
    void setSetting(crash?.setting ?? enabledKey(manifest.id), true);
  };
  return (
    <section
      data-feature={manifest.id}
      data-feature-depth={depth}
      className={`overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)] ${depth > 0 ? "ml-6" : ""}`}
    >
      <div className="flex items-start justify-between gap-4 px-4 py-3.5">
        <div className="min-w-0 flex-1">
          <div className="text-[13px] font-medium text-[var(--text-primary)]">
            {manifest.name}{" "}
            <span className="font-normal text-[var(--text-muted)]">v{manifest.version}</span>
          </div>
          <div className="mt-0.5 text-[13px] text-[var(--text-muted)]">{manifest.description}</div>
          {manifest.memory && (
            <div className="mt-1 text-[12px] text-[var(--text-muted)]">
              Memory: {manifest.memory.level}. {manifest.memory.note}
            </div>
          )}
          {(failure || crash) && (
            <div
              role="alert"
              data-feature-failure={manifest.id}
              className="mt-1.5 text-[12px] text-[var(--text-primary)]"
            >
              {crash
                ? `Turned off after a crash (${crash.boundary}).`
                : `Failed in ${failure?.boundary} at ${new Date(failure?.at ?? 0).toLocaleTimeString()}${sessionOff ? " and turned off until Writer restarts" : ""}.`}{" "}
              <button
                type="button"
                onClick={turnBackOn}
                className="text-[var(--link-color)] hover:underline"
              >
                Turn back on
              </button>
            </div>
          )}
        </div>
        <BooleanControl
          value={enabled}
          label={`${manifest.name} feature`}
          onChange={(v) => {
            if (v) clear(manifest.id);
            void setSetting(enabledKey(manifest.id), v);
          }}
        />
      </div>
    </section>
  );
}

/** Settings > Features: one row per built-in feature, generated from the manifests. */
export function FeaturesSection({
  manifests = DESKTOP_MANIFESTS,
}: {
  manifests?: readonly FeatureManifest[];
}) {
  const settings = useAllSettings();
  // a host-only feature has no desktop row even if a manifest list names it; a nested feature is
  // listed under its parent and only while the parent is on
  const visible = desktopManifests(manifests);
  const rows = nestUnderParent(
    visible.filter((m) => parentSwitchOn(m, settings, visible)),
    (m) => m.id,
    (m) => m.parent,
  );
  return (
    <div className="flex flex-col gap-3">
      <p className="mb-1 text-[13px] text-[var(--text-muted)]">
        Turn features off to save memory. Core editing, tabs and the sidebar always run.
      </p>
      {rows.map(({ item, depth }) => (
        <FeatureRow key={item.id} manifest={item} depth={depth} />
      ))}
    </div>
  );
}
