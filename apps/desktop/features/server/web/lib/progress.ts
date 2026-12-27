// What a start, an update and the checks of another machine are doing now, in words to show.
import type { RemoteStep, StartPhase } from "../ipc";

export const PHASES: Record<StartPhase, string> = {
  pull: "Downloading image…",
  stop: "Stopping…",
  start: "Starting…",
  "open-vault": "Opening vault…",
  pair: "Pairing…",
  restore: "Starting the old version again…",
};

/** The checks of another machine, in the order they run. */
export const REMOTE_STEPS: readonly { step: RemoteStep; label: string }[] = [
  { step: "docker", label: "Docker on this computer" },
  { step: "ssh", label: "SSH to the machine" },
  { step: "remote-docker", label: "Docker on the machine" },
  { step: "context", label: "Docker context" },
  { step: "verify", label: "Docker through the context" },
];
