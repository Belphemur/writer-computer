// What a start of a server is doing now, told the same way by the setup dialog, by the row's Start and
// by its Update.
import * as ipc from "../ipc";

export type StartPhase = ipc.StartPhase;

const PHASES: Record<StartPhase, string> = {
  pull: "Downloading image…",
  stop: "Stopping…",
  start: "Starting…",
  "open-vault": "Opening vault…",
  pair: "Pairing…",
  restore: "Starting the old version again…",
};
export const phaseLabel = (phase: StartPhase | null) => PHASES[phase ?? "start"];

const isAbout = (told: ipc.StartOf, of: ipc.StartOf) =>
  told.hostId === of.hostId && told.context === of.context;

/** Runs the `start` of `of` and tells its phases, null once it is over. It listens before the start
 *  is asked for, or the first phase is missed; a start that cannot be followed still runs. */
export async function withStartProgress<T>(
  of: ipc.StartOf,
  onPhase: (phase: StartPhase | null) => void,
  start: () => Promise<T>,
): Promise<T> {
  const stopListening = await ipc
    .listenStartProgress((p) => isAbout(p, of) && onPhase(p.phase))
    .catch(() => () => {});
  try {
    return await start();
  } finally {
    stopListening();
    onPhase(null);
  }
}
