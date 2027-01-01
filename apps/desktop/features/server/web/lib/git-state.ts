// What a server's Git is, in words (SPECs/server-mode-spec.md §5.2, ADR 2026-12-30 "sync a server's
// vault over SSH", decision 2): one state for the row in Settings and for the dialog's step.
import type { GitView } from "../ipc";

/** The server's token, and the one that takes its place once it was seen to work. */
export const TOKEN_SECRET = "features.git.token";
export const NEXT_TOKEN_SECRET = "features.git.token-next";

/** Is `url` the `https` address of `remote`, which a server says without the scheme and `.git`? */
export const isRemote = (url: string, remote: string) =>
  url
    .replace(/^https:\/\//, "")
    .replace(/\/+$/, "")
    .replace(/\.git$/, "") === remote;

/** What the server does right now, if anything. */
export const isBusy = ({ status }: GitView) =>
  Boolean(status.syncing || status.cloning || status.step);

/** The key to put on the forge: the one that is to take over, else the one in use. */
export const shownKey = ({ status }: GitView) => status.ssh?.nextKey ?? status.ssh?.key ?? null;

/** The failures of a key that is not on the forge, or not as it has to be. */
const REFUSED = new Set(["auth", "not-found", "read-only"]);

/** A key that worked, and that the forge refuses now: somebody deleted it there. */
const keyRefused = ({ status: { auth, errorKind } }: GitView) =>
  auth !== "token" && REFUSED.has(errorKind ?? "");

/** There is a key that was not seen to work, or does no more: it waits to be added. */
export const keyWaits = (v: GitView) => {
  const { ssh } = v.status;
  return Boolean(ssh && (ssh.nextKey ?? (ssh.verified && !keyRefused(v) ? null : ssh.key)));
};

/** The host showed a key the user did not accept: nothing goes on before they looked. */
export const hostKeyWaits = ({ status: { ssh } }: GitView) =>
  Boolean(ssh && ssh.scanned.length > 0 && !ssh.hostKeyAccepted);

/** What is set up works, or nothing is to sync: an older key is of no use any more. */
export const isSettled = (v: GitView) => {
  const { remote, kind, ssh, error } = v.status;
  const alone = kind === "private" && !remote && !ssh;
  return (Boolean(remote) || alone) && !isBusy(v) && !error && !keyWaits(v) && !hostKeyWaits(v);
};

export type GitTone = "muted" | "warning" | "danger";
export interface GitLine {
  text: string;
  tone: GitTone;
  /** A second line: what to try. */
  more?: string;
}

const clock = (seconds: number) =>
  new Date(seconds * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

const STEP_LABEL = {
  key: "Making the key…",
  "host-key": "Reading the host key…",
  read: "Checking read access…",
  write: "Checking write access…",
  sync: "Syncing…",
} as const;

const WAY_LABEL = {
  "deploy-key": "Deploy key",
  "mounted-key": "Key file",
  token: "Token",
} as const;

/** The failures of a key that is not on the forge yet. */
const NOT_ADDED = new Set(["auth", "not-found"]);

/** The failure, in the words of what is set up. The server's own line where nothing is known better. */
function failure(v: GitView): GitLine | null {
  const { error, errorKind, ssh, auth } = v.status;
  if (!error) return null;
  const danger = (text: string, more?: string): GitLine => ({ text, tone: "danger", more });
  // (a key can wait beside a token that is in use)
  if (!ssh || auth === "token") return danger(error);
  switch (errorKind) {
    case "auth":
      return danger(`${v.site} does not know this key`);
    case "not-found":
      return danger(`This key does not open ${v.repo ?? "the repository"}`);
    case "read-only":
      return danger("The key cannot write", "Add it again with write access");
    case "host-key":
      return danger(`The host key of ${ssh.host} changed. Nothing was sent.`);
    case "offline":
    case "timeout":
      return danger(
        `${ssh.host} did not answer on port ${ssh.port}`,
        v.otherPort ? `Try ${v.otherPort}` : undefined,
      );
    default:
      return danger(error);
  }
}

/** The one line about it, the gravest first. `patient`: a key that does not work yet still waits. */
export function gitLine(v: GitView, patient = false): GitLine {
  const s = v.status;
  const line = (text: string, tone: GitTone = "muted"): GitLine => ({ text, tone });
  if (s.kind === "clone") return line(s.attention ?? "This folder is a clone: shown only");
  if (s.step) return line(STEP_LABEL[s.step]);
  if (s.cloning) return line("Downloading the notes…");
  if (s.syncing) return line("Syncing…");
  const failed = failure(v);
  const notYet = patient && keyWaits(v) && NOT_ADDED.has(s.errorKind ?? "");
  if (failed && !notYet) return failed;
  if (keyWaits(v)) {
    const own = shownKey(v)?.source === "mounted";
    return line(own ? "Check the key file" : `Add the deploy key on ${v.site}`, "warning");
  }
  if (hostKeyWaits(v)) return line("Check the host key", "warning");
  if (s.conflicts)
    return line(s.conflicts === 1 ? "1 conflict" : `${s.conflicts} conflicts`, "warning");
  if (s.kind === "not-set-up") return line("Not set up");
  if (s.identityError) return line("No name and email for the versions", "warning");
  if (s.attention) return line(s.attention, "warning");
  if (!s.remote) return line("Versions stay on this server");
  const synced = s.lastSync ? `Synced ${clock(s.lastSync)}` : "Not synced yet";
  return line([s.auth && WAY_LABEL[s.auth], synced].filter(Boolean).join(" · "));
}
