import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { BUTTON } from "@/components/rule-list";
import { linkHandlers } from "@/lib/link-activation";
import { useRovingTablist } from "@/hooks/use-roving-tablist";
import { useAllSettings, useSetSetting } from "@/hooks/use-settings";
import {
  EFFORT_OPTIONS,
  isModelOn,
  refreshBackendModels,
  withCustomModels,
  type BackendModel,
} from "@/lib/features/agent-backends";
import { useBackendModels } from "@/hooks/use-backend-models";
import { useSettingList } from "@features/agent/web/hooks/use-enabled-agent-models";
import { effortFor, effortLevelsOf } from "@features/agent/web/lib/live-models";
import { FeaturePane } from "@/components/feature-pane";
import {
  deriveBackendStatus,
  detectBackend,
  useBackends,
  type AgentBackendDescriptor,
  type BackendGlyph,
  type BackendStatus,
  type DetectedBinary,
} from "@features/agent/web/lib/backends";
import {
  modelIdToSetting,
  modelSettingToId,
  DEFAULT_MODEL_ID,
} from "@features/agent/web/lib/model-ids";
import { PERMISSION_MODE_LABEL } from "@features/agent/web/lib/agent-settings";
import {
  detectUsableBackends,
  resolveDefaultBackend,
  useBackendUsability,
  useUsableBackends,
} from "@features/agent/web/stores/backend-usability";
import { SETTINGS_SCHEMA } from "@/lib/settings-schema";
import { AgentConfigureDialog, locateBinary } from "./agent-configure";
import { AgentShellRules } from "./agent-shell-rules";
import { AgentMcp } from "./agent-mcp";
import { AgentMemory } from "./agent-memory";
import { AgentSkills } from "./agent-skills";
import { AgentModels } from "./agent-models";
import { Dropdown } from "@/components/dropdown/dropdown";
import { ROW, SelectRow } from "@/components/settings-panel/select-row";
import { TierModels } from "./tier-models";
import { SettingRows } from "@/components/settings-panel/setting-rows";

const text = (v: unknown, fallback: string): string => (typeof v === "string" ? v : fallback);
const NO_MODELS: readonly BackendModel[] = [];

const CARD =
  "overflow-hidden rounded-2xl border border-[var(--line-subtler)] bg-[var(--surface-card)]";
const COMING_SOON_NOTE = 'Coming soon. See "Other backends" in the agent spec.';

function Glyph({ glyph, size = 18 }: { glyph: BackendGlyph; size?: number }) {
  // Writer's own marks, not vendor logos: a spark for Claude, a letter tile for the rest.
  if (glyph === "claude") {
    return (
      <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">
        <path d="M12 2l1.8 6.2L20 10l-6.2 1.8L12 18l-1.8-6.2L4 10l6.2-1.8L12 2z" />
        <path d="M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8L19 15z" />
      </svg>
    );
  }
  return (
    <span
      aria-hidden="true"
      style={{ width: size, height: size, fontSize: size * 0.6 }}
      className="inline-flex items-center justify-center rounded-md border border-current font-semibold"
    >
      {glyph}
    </span>
  );
}

function BackendTabs({
  backends,
  activeId,
  defaultId,
  onSelect,
}: {
  backends: readonly AgentBackendDescriptor[];
  activeId: string;
  /** The backend new chats start on; its tab carries the mark. Null: no marks (one agent usable). */
  defaultId: string | null;
  onSelect: (id: string) => void;
}) {
  const listRef = useRef<HTMLDivElement>(null);
  const available = backends.filter((b) => b.status === "available");
  const onKeys = useRovingTablist(listRef, {
    ids: available.map((b) => b.id),
    selectedId: activeId,
    onSelect,
  });
  return (
    <div
      ref={listRef}
      role="tablist"
      aria-label="Agent backend"
      onKeyDown={onKeys}
      className="mb-4 flex flex-wrap gap-2"
    >
      {backends.map((b) => {
        const active = b.id === activeId;
        const soon = b.status === "coming-soon";
        return (
          <button
            key={b.id}
            type="button"
            role="tab"
            aria-selected={active}
            aria-disabled={soon || undefined}
            disabled={soon}
            tabIndex={active ? 0 : -1}
            data-agent-backend-tab={b.id}
            onClick={() => onSelect(b.id)}
            title={soon ? COMING_SOON_NOTE : undefined}
            className={`flex h-8 items-center gap-1.5 rounded-full px-3 text-[13px] transition-colors ${
              active
                ? "bg-[var(--accent)] text-white"
                : "border border-[var(--line-subtle)] text-[var(--text-secondary)]"
            } ${soon ? "cursor-not-allowed opacity-55" : ""}`}
          >
            <Glyph glyph={b.glyph} size={14} />
            {b.label}
            {soon && <span className="text-[10px] uppercase tracking-wide">Soon</span>}
            {b.id === defaultId && (
              <span data-agent-default-mark className="text-[10px] uppercase tracking-wide">
                Default
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}

/** Detects the backend's program on mount and whenever `agent.binary-path` changes. */
function useBackendStatus(backend: AgentBackendDescriptor, override: string) {
  const [info, setInfo] = useState<DetectedBinary | null>(null);
  const [error, setError] = useState<string | null>(null);
  const detect = useCallback(async () => {
    setError(null);
    setInfo(null);
    try {
      setInfo(await detectBackend(backend, override || null));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [backend, override]);
  useEffect(() => {
    void detect();
  }, [detect]);
  return { status: deriveBackendStatus(backend, info, error), info, redetect: detect };
}

function StatusBadge({ status }: { status: BackendStatus }) {
  const base = "inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium";
  switch (status.kind) {
    case "ready":
      return (
        <span
          data-agent-status="ready"
          className={`${base} bg-[var(--success-soft)] text-[var(--success)]`}
        >
          ✓ Ready{status.version ? ` · ${status.version}` : ""}
        </span>
      );
    case "checking":
      return (
        <span data-agent-status="checking" className={`${base} text-[var(--text-muted)]`}>
          Checking…
        </span>
      );
    case "not-found":
      return (
        <span
          data-agent-status="not-found"
          className={`${base} bg-[var(--surface-subtle)] text-[var(--text-secondary)]`}
        >
          Not found
        </span>
      );
    case "needs-sign-in":
      return (
        <span
          data-agent-status="needs-sign-in"
          className={`${base} bg-[var(--surface-subtle)] text-[var(--text-secondary)]`}
        >
          Needs sign-in
        </span>
      );
    case "unsupported-version":
      return (
        <span
          data-agent-status="unsupported-version"
          className={`${base} bg-[var(--warning-soft)] text-[var(--warning)]`}
        >
          Unsupported version
        </span>
      );
    case "error":
      return (
        <span data-agent-status="error" className={`${base} text-[var(--danger)]`}>
          Could not check
        </span>
      );
  }
}

/** A refused version says what to do (the reason is the backend's); an advised minimum says it
 *  may still work. */
function unsupportedVersionText(
  status: Extract<BackendStatus, { kind: "unsupported-version" }>,
  backend: AgentBackendDescriptor,
): string {
  if (status.enforced && status.issue === "newerMajor") {
    // the major line of the minimum ("2.x"), not a second comparison
    const line = `${status.minVersion.split(".")[0]}.x`;
    return `${status.path}  ${status.version}. Not supported yet: Writer supports ${backend.product} ${line} from ${status.minVersion}.`;
  }
  if (status.enforced) {
    return `${status.path}  ${status.version}. Not supported: update to ${status.minVersion} or newer.`;
  }
  return `${status.path}  ${status.version}. ${
    status.minVersion ? `Tested with ${status.minVersion} and later; ` : ""
  }it may still work.`;
}

function statusDetail(status: BackendStatus, backend: AgentBackendDescriptor): string {
  switch (status.kind) {
    case "ready":
      return status.path;
    case "not-found":
      return `${backend.product} was not found on this computer.`;
    case "needs-sign-in":
      return `${status.path}. ${backend.signIn.hint}`;
    case "unsupported-version":
      return unsupportedVersionText(status, backend);
    case "error":
      return status.message;
    case "checking":
      return `Looking for the ${backend.program} program…`;
  }
}

/** Settings rows of the generic kind, rendered with the shared `SettingRows`. */
function SchemaRows({ keys }: { keys: readonly string[] }) {
  return <SettingRows defs={keys.flatMap((k) => SETTINGS_SCHEMA.filter((d) => d.key === k))} />;
}

/** Settings > Agent: the same layout as Copilot's agent settings, on Writer's own components. */
export function AgentSection() {
  const backends = useBackends();
  const settings = useAllSettings();
  const setSetting = useSetSetting();
  const usable = useUsableBackends();
  const usableMap = useBackendUsability((s) => s.usable);
  const defaultId = resolveDefaultBackend(settings["agent.default-backend"], backends, usableMap);
  // null: follow the default (the page opens on it, and on it again once detection settles)
  const [pickedId, setPickedId] = useState<string | null>(null);
  const activeId = pickedId ?? defaultId;
  // a tab whose feature was turned off falls back to Claude's (the first entry)
  const backend =
    backends.find((b) => b.id === activeId && b.status === "available") ?? backends[0]!;
  const choosable = usable.length >= 2;
  const isDefault = backend.id === defaultId;
  const [configuring, setConfiguring] = useState(false);
  const override = text(settings[backend.keys.binaryPath], "");
  const { status, redetect: detect } = useBackendStatus(backend, override);
  // The built-in layout lists the backend's own models: the list is asked again whenever the page
  // opens (the last one shows meanwhile); a backend with its own panel does that in its panel.
  // Re-detect asks again for either, through the one loader.
  const live = backend.modelsSource === "live";
  const listsModels = live && !(backend.settingsPanel && backend.owner);
  const {
    state: modelsState,
    refreshing: refreshingModels,
    failure: modelsFailure,
  } = useBackendModels(listsModels ? backend : null, { refreshOnMount: true });
  const refreshModels = useCallback(() => {
    if (live) refreshBackendModels(backend).catch(() => {}); // the reason is `failure`
  }, [live, backend]);
  const redetect = useCallback(async () => {
    refreshModels();
    await detect();
  }, [detect, refreshModels]);
  useEffect(() => {
    void detectUsableBackends();
  }, [backends]);
  // The backend's own tab body, when it contributes one; Claude's built-in layout otherwise.
  const panel = useMemo(
    () =>
      backend.settingsPanel && backend.owner
        ? { owner: backend.owner, load: backend.settingsPanel }
        : null,
    [backend],
  );

  const model = text(settings["agent.model"], "");
  const effort = text(settings["agent.effort"], "default");
  const disabledModels = useSettingList(backend.keys.disabledModels);
  const customModels = useSettingList(backend.keys.customModels);
  const listed = modelsState.status === "ready" ? modelsState.models : NO_MODELS;
  const models = useMemo(() => withCustomModels(listed, customModels), [listed, customModels]);
  const modelId = modelSettingToId(model);
  // the models on, the default always, and the one stored even when it is off or unknown
  const modelOptions = useMemo(() => {
    const rows = [
      { value: DEFAULT_MODEL_ID, label: "Agent default" },
      ...models
        .filter((m) => m.id !== DEFAULT_MODEL_ID && isModelOn(m, disabledModels, []))
        .map((m) => ({ value: m.id, label: m.label })),
    ];
    if (!rows.some((r) => r.value === modelId)) rows.push({ value: modelId, label: modelId });
    return rows;
  }, [models, disabledModels, modelId]);
  // the levels the chosen model offers; one the list does not describe may take any
  const levels = effortLevelsOf(models, modelId);
  const effortOk = levels === null || levels.length > 0;
  // what a start sends (`effortFor`, the rule of the start): a stored level the model does not
  // list shows as Default because it is not sent
  const effortSent = effortFor(models, modelId, effort === "default" ? null : effort);
  const effortOptions = EFFORT_OPTIONS.filter(
    (o) => o.value === "default" || levels === null || levels.includes(o.value),
  );

  async function locate() {
    const picked = await locateBinary(backend.program);
    if (picked) await setSetting(backend.keys.binaryPath, picked);
  }

  return (
    <section className="mb-10" data-agent-section>
      <BackendTabs
        backends={backends}
        activeId={backend.id}
        defaultId={choosable ? defaultId : null}
        onSelect={setPickedId}
      />
      <div className={CARD}>
        <div className={ROW} data-agent-header>
          <div className="flex min-w-0 flex-1 items-start gap-3">
            <span className="mt-0.5 text-[var(--text-primary)]">
              <Glyph glyph={backend.glyph} size={22} />
            </span>
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <span className="text-[14px] font-semibold text-[var(--text-primary)]">
                  {backend.label}
                </span>
                <StatusBadge status={status} />
                {choosable && !isDefault && usableMap[backend.id] === true && (
                  <button
                    type="button"
                    data-agent-make-default
                    className="rounded-md px-1.5 text-[12px] text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)] hover:text-[var(--text-primary)]"
                    onClick={() => void setSetting("agent.default-backend", backend.id)}
                  >
                    Make default
                  </button>
                )}
              </div>
              <div
                data-agent-binary-status
                className="mt-0.5 select-text break-all font-mono text-[12px] text-[var(--text-muted)]"
              >
                {statusDetail(status, backend)}
              </div>
              {status.kind === "not-found" && (
                <div className="mt-2 flex gap-2">
                  <button
                    type="button"
                    className={BUTTON}
                    {...(backend.installUrl
                      ? linkHandlers({ kind: "url", href: backend.installUrl })
                      : {})}
                  >
                    Install instructions
                  </button>
                  <button type="button" className={BUTTON} onClick={() => void locate()}>
                    Locate…
                  </button>
                </div>
              )}
            </div>
          </div>
          <div className="flex shrink-0 flex-col items-end gap-1.5">
            {!panel && (
              <button type="button" className={BUTTON} onClick={() => setConfiguring(true)}>
                Configure
              </button>
            )}
            <button
              type="button"
              className="rounded-md px-1.5 text-[12px] text-[var(--text-muted)] hover:bg-[var(--item-hover-bg)] hover:text-[var(--text-primary)]"
              onClick={() => void redetect()}
            >
              Re-detect
            </button>
          </div>
        </div>

        {panel ? (
          <FeaturePane contribution={panel} />
        ) : (
          <>
            <SelectRow
              title="Default model"
              description="Used for new chats on this agent. Open chats switch on their next turn."
            >
              <Dropdown
                ariaLabel="Default model"
                value={modelSettingToId(model)}
                options={modelOptions}
                onChange={(id) => void setSetting("agent.model", modelIdToSetting(id))}
              />
            </SelectRow>
            <SelectRow
              title="Default effort"
              description={
                effortOk
                  ? "How hard the model thinks by default."
                  : "The selected model has no effort levels."
              }
            >
              <Dropdown
                ariaLabel="Default effort"
                disabled={!effortOk}
                value={effortSent ?? "default"}
                options={effortOptions}
                onChange={(level) => void setSetting("agent.effort", level)}
              />
            </SelectRow>

            <AgentModels
              backendLabel={backend.label}
              models={models}
              disabled={disabledModels}
              custom={customModels}
              loading={refreshingModels}
              failure={
                modelsFailure ?? (modelsState.status === "error" ? modelsState.message : null)
              }
              onDisabledChange={(next) => void setSetting(backend.keys.disabledModels!, next)}
              onCustomChange={(next) => void setSetting(backend.keys.customModels!, next)}
              onRetry={refreshModels}
            />
            <SchemaRows keys={["agent.max-concurrent-chats"]} />
          </>
        )}
        <AgentMcp backendId={backend.id} />
      </div>

      {panel ? (
        <SchemaRows keys={["agent.permission-mode"]} />
      ) : (
        <>
          <h2 className="mt-8 mb-1 text-[13px] font-medium text-[var(--text-muted)]">
            Auto mode permissions
          </h2>
          <p className="mb-3 text-[13px] text-[var(--text-muted)]">
            The permission mode decides what the agent may do without asking:{" "}
            {Object.entries(PERMISSION_MODE_LABEL)
              .map(([k, v]) => `${k} (${v})`)
              .join(", ")}
            . <code>auto</code> is Claude Code&apos;s own auto mode: it lets a classifier approve
            routine actions and still asks for risky ones. Where the backend has no classifier of
            its own, Writer answers in its place and asks only for risky calls (a destructive tool,
            an overwrite, an edit outside the vault, a shell command its check refuses outright).
            Writer never offers a mode that skips permission checks. The rules below are passed to
            every chat as <code>--allowedTools</code> and <code>--disallowedTools</code>; a deny
            rule always wins.
          </p>
          <SchemaRows
            keys={["agent.permission-mode", "agent.allowed-tools", "agent.disallowed-tools"]}
          />
        </>
      )}

      <h2 className="mt-8 mb-3 text-[13px] font-medium text-[var(--text-muted)]">
        Chats and context
      </h2>
      <SchemaRows
        keys={[
          "agent.attach-active-note",
          "agent.attach-selection",
          "agent.share-open-tabs",
          "agent.show-turn-changes",
          "agent.inject-agents-md",
          "agent.chats-keep-days",
          "agent.auto-title-chats",
          "agent.restore-chats",
          "agent.orchestrate",
          "agent.show-thinking",
          "agent.copy-on-select",
          "agent.auto-reload",
          "agent.pane-width",
          "agent.pane-open",
        ]}
      />

      <AgentMemory />

      <AgentShellRules />

      <AgentSkills backendId={backend.id} />
      <SchemaRows keys={["workspace.managed-agent-skills"]} />

      {!panel && (
        <>
          <h2 className="mt-8 mb-1 text-[13px] font-medium text-[var(--text-muted)]">
            Sub-agent models
          </h2>
          <p className="mb-3 text-[13px] text-[var(--text-muted)]">
            Each sub-agent role runs on a model tier, and each tier has one model for this agent.
            The cheap tier also writes automatic chat titles.
          </p>
          <TierModels models={models} disabled={disabledModels} />
        </>
      )}
      {configuring && !panel && (
        <AgentConfigureDialog
          onClose={() => setConfiguring(false)}
          onRedetect={() => void redetect()}
        />
      )}
    </section>
  );
}
