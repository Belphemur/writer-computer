// The slice of `server-work-store` the components read.
import { useServerWork } from "../stores/server-work-store";

export const useUnusedContexts = () => useServerWork((s) => s.unusedContexts);
