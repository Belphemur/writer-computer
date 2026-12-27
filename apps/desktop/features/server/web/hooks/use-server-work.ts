// The slices of `server-work-store` the components read.
import { useServerWork } from "../stores/server-work-store";

/** The update of one server that runs, or how the last one failed. */
export const useServerUpdate = (id: string) => useServerWork((s) => s.updates[id]);

export const useAnyServerUpdating = () =>
  useServerWork((s) => Object.values(s.updates).some((u) => u.running));

export const useUnusedContexts = () => useServerWork((s) => s.unusedContexts);
