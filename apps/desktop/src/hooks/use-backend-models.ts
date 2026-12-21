import { useEffect, useState } from "react";
import {
  backendModelsFailure,
  invalidateBackendModels,
  isBackendModelsFetching,
  knownBackendModels,
  loadBackendModels,
  onBackendModelsChanged,
  onBackendModelsInvalidated,
  refreshBackendModels,
  type BackendModel,
} from "@/lib/features/agent-backends";

export type BackendModelsState =
  | { status: "loading" }
  | { status: "ready"; models: BackendModel[] }
  | { status: "error"; message: string };

type Source = { backendId?: string; id?: string; models?: () => Promise<BackendModel[]> };

/** The live model list of an agent backend, through the one shared loader: the chip and a
 *  backend's Settings panel read the same cached answer. `reload` forgets it and asks again, for
 *  every reader. `backend` null: not wanted (a backend with no list).
 *
 *  `refreshOnMount` asks the backend again when the reader appears (a Settings page opening) while
 *  the last list stays on screen: `refreshing` says one is running, and `failure` why the last one
 *  failed (the list shown is then the last one known, never a baked-in one). `refresh` is the same
 *  on demand (Re-detect); one already running is the answer, never a second. */
export function useBackendModels(
  backend: Source | null,
  opts: { refreshOnMount?: boolean } = {},
): {
  state: BackendModelsState;
  reload: () => void;
  refresh: () => void;
  refreshing: boolean;
  failure: string | null;
} {
  const [state, setState] = useState<BackendModelsState>({ status: "loading" });
  const [version, setVersion] = useState(0);
  const [, render] = useState(0);
  const key = backend ? (backend.backendId ?? backend.id ?? "") : "";
  useEffect(() => onBackendModelsInvalidated(() => setVersion((v) => v + 1)), []);
  useEffect(() => onBackendModelsChanged(() => render((n) => n + 1)), []);
  const refreshOnMount = opts.refreshOnMount === true;
  useEffect(() => {
    if (backend && refreshOnMount) refreshBackendModels(backend).catch(() => {});
    // `backend` is the registry's stable object: its id is the identity
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, refreshOnMount]);
  useEffect(() => {
    if (!backend) return;
    let cancelled = false;
    setState((s) => (s.status === "ready" ? s : { status: "loading" }));
    loadBackendModels(backend).then(
      (models) => !cancelled && setState({ status: "ready", models }),
      (e: unknown) =>
        !cancelled &&
        setState({ status: "error", message: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, version]);
  const failure = backend ? backendModelsFailure(key) : null;
  const known = backend ? knownBackendModels(key) : [];
  // a failed load that has an older list to show keeps it (the reason is `failure`)
  const shown: BackendModelsState =
    state.status === "error" && known.length > 0 ? { status: "ready", models: [...known] } : state;
  return {
    state: shown,
    reload: () => invalidateBackendModels(key),
    refresh: () => {
      if (backend) refreshBackendModels(backend).catch(() => {});
    },
    refreshing: backend ? isBackendModelsFetching(key) : false,
    failure,
  };
}
