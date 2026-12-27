// What Settings > Server knows that must outlive its page: how the last action on a server failed and
// what a start or an update is doing (an update takes minutes, and its reply comes whether or not its
// row is still shown), and the Docker contexts Writer made that no server uses yet. That something
// runs on a server is the app's to say (`HostSummary.operation`), never this store's.
import { create } from "zustand";
import type { StartPhase } from "../ipc";
import { createByKey } from "../lib/state";

/** Why the last action on a server failed. `forget`: a removal began and failed, so the entry can be
 *  dropped without the server. `gone`: that removal is known to have taken the container. `logs`: the
 *  app kept the logs of what failed. */
export interface Failure {
  text: string;
  forget: boolean;
  gone?: boolean;
  logs?: boolean;
}

/** By the server's id. */
export const serverFailures = createByKey<Failure>();
export const serverPhases = createByKey<StartPhase>();

interface ServerWorkState {
  unusedContexts: readonly string[];
}

export const useServerWork = create<ServerWorkState>(() => ({ unusedContexts: [] }));
const { getState, setState } = useServerWork;

export function contextMade(name: string): void {
  if (getState().unusedContexts.includes(name)) return;
  setState((s) => ({ unusedContexts: [...s.unusedContexts, name] }));
}

/** A server uses it, or the user has read about it. */
export function contextSettled(name: string): void {
  if (!getState().unusedContexts.includes(name)) return;
  setState((s) => ({ unusedContexts: s.unusedContexts.filter((n) => n !== name) }));
}
