// The setup dialog's Docker target step around its fields: where the server runs, where its data is
// and what protects it (SPECs/server-mode-spec.md §5.1 "Volumes", §5.4).
import * as ipc from "../ipc";
import { BUTTON } from "../lib/ui";
import { Command } from "./remote-target";

const HINT = "text-[12px] text-[var(--text-muted)]";

/** The machine a context is on, as the dialog names it. */
const machineOf = (context: string, local: boolean) => (local ? "this computer" : context);

export function TargetChoice({
  remote,
  onChange,
}: {
  remote: boolean;
  onChange: (remote: boolean) => void;
}) {
  const option = (value: boolean, label: string) => (
    <button
      type="button"
      role="radio"
      aria-checked={remote === value}
      className={`${BUTTON} flex-1 ${remote === value ? "border-[var(--link-color)]" : ""}`}
      data-test={value ? "server-target-remote" : "server-target-local"}
      onClick={() => onChange(value)}
    >
      {label}
    </button>
  );
  return (
    <div role="radiogroup" aria-label="Where the server runs" className="flex gap-2">
      {option(false, "This computer")}
      {option(true, "Another machine")}
    </div>
  );
}

export function VaultPlace({ context, local }: { context: string; local: boolean }) {
  return (
    <p className={HINT} data-test="server-vault-place">
      {local ? "A folder on this computer." : `A folder on ${context}, not on this computer.`}
    </p>
  );
}

export function DataPlace({ context, local }: { context: string; local: boolean }) {
  return (
    <div className={HINT} data-test="server-data-place">
      <p>
        Settings, logins and keys: the Docker volume {ipc.dataVolume} on {machineOf(context, local)}
        .
      </p>
      <p>
        Writer does not encrypt the server's data: it is as protected as that machine's disk
        (FileVault, LUKS or the provider's volume encryption).
      </p>
    </div>
  );
}

/** A context Writer made that no server uses: it stays until the user removes it. */
export function UnusedContext({ name }: { name: string }) {
  return (
    <div className={HINT} data-test="server-unused-context">
      <p>Writer made the Docker context {name}. No server uses it yet. To remove it:</p>
      <Command text={`docker context rm ${name}`} />
    </div>
  );
}
