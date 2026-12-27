// What Settings > Server started and may outlive its page: the update of a server, which takes
// minutes, with how the last one failed, and the Docker contexts Writer made that no server uses
// yet. An update is owned here, so its reply ends it whether or not its row is still shown.
import { create } from "zustand";
import * as ipc from "../ipc";
import { message } from "../lib/ui";

export interface UpdateWork {
  running: boolean;
  phase: ipc.StartPhase | null;
  /** Why the last one failed. */
  error: string | null;
}

interface ServerWorkState {
  /** By the server's id; none was started, or its failure is history. */
  updates: Readonly<Record<string, UpdateWork>>;
  unusedContexts: readonly string[];
}

export const useServerWork = create<ServerWorkState>(() => ({ updates: {}, unusedContexts: [] }));
const { getState, setState } = useServerWork;

const setUpdate = (id: string, work: UpdateWork) =>
  setState((s) => ({ updates: { ...s.updates, [id]: work } }));

/** Updates a server; a repeat while it runs does nothing. Never rejects: the failure is kept. */
export async function runUpdate(id: string): Promise<void> {
  if (getState().updates[id]?.running) return;
  setUpdate(id, { running: true, phase: null, error: null });
  // an update that cannot be followed still runs, and still ends with its reply
  const stopListening = await ipc
    .listenStartProgress((p) => {
      if (p.host === id) setUpdate(id, { running: true, phase: p.phase, error: null });
    })
    .catch(() => () => {});
  let error: string | null = null;
  try {
    await ipc.updateHost(id);
  } catch (e) {
    error = message(e);
  } finally {
    stopListening();
    setUpdate(id, { running: false, phase: null, error });
  }
}

/** Something else was done to the server: how its last update failed is history. */
export function forgetUpdateFailure(id: string): void {
  if (!getState().updates[id]?.error) return;
  setState((s) => {
    const { [id]: _, ...updates } = s.updates;
    return { updates };
  });
}

export function contextMade(name: string): void {
  if (getState().unusedContexts.includes(name)) return;
  setState((s) => ({ unusedContexts: [...s.unusedContexts, name] }));
}

/** A server uses it, or the user has read about it. */
export function contextSettled(name: string): void {
  if (!getState().unusedContexts.includes(name)) return;
  setState((s) => ({ unusedContexts: s.unusedContexts.filter((n) => n !== name) }));
}
