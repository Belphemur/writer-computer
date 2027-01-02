// Secrets store: the single write path between Settings > Secrets and the OS credential store.
// It holds secret NAMES only. Values go in through `save` (write-only) and are never kept here.
// After a write it mirrors the change into the running plugin host's cache (`syncSecret`) so a
// plugin's getSecret/SecretComponent sees it without a restart.
import { create } from "zustand";
import {
  secretErrorText,
  tauriSecretsClient,
  type SecretConsumer,
  type SecretEntry,
  type SecretsClient,
} from "@/lib/secrets-client";
import { newestQuestion } from "@/lib/newest";
import { emitSecretsChanged, emitSecretsReady } from "@/lib/features/workspace-events";

interface SecretsState {
  ids: readonly string[];
  /** Each secret with the consumers it is granted to (names only), and the consumers to offer. */
  entries: readonly SecretEntry[];
  consumers: readonly SecretConsumer[];
  /** "error" = the credential store could not be read (`error` says why). */
  status: "idle" | "loading" | "ready" | "error";
  error: string | null;
  /** Last failed set/delete. */
  actionError: string | null;
  busy: boolean;

  refresh: () => Promise<void>;
  /** Opens the secret-entry window for `id` (new or replaced): the value is typed there and never
   *  passes through this store. Resolves true when the window opened. */
  enter: (id: string) => Promise<boolean>;
  /** Opens it to export secrets to an encrypted file, or to import one. */
  openExport: () => Promise<boolean>;
  openImport: () => Promise<boolean>;
  /** The window stored something: the plugin host and this list read it again. Called for the whole
   *  main window by `use-menu-events`, so Settings can be closed meanwhile. */
  entered: () => Promise<void>;
  /** The agent's use of `id` now covers every project. Resolves true on success. */
  widenAgent: (id: string) => Promise<boolean>;
  remove: (id: string) => Promise<boolean>;
  /** A toggle: takes effect at once (the write is the grant). Resolves true on success. */
  setAccess: (id: string, consumer: string, on: boolean) => Promise<boolean>;
}

let client: SecretsClient = tauriSecretsClient;
/** Test seam. */
export function setSecretsClient(next: SecretsClient): void {
  client = next;
}

/** Hears that the secret-entry window stored something, for a page's own list; returns the
 *  unsubscribe. */
export const onSecretEntryDone = (cb: () => void) => client.onEntryDone(cb);

export const useSecretsStore = create<SecretsState>((set, get) => {
  const askEntries = newestQuestion();
  // After a write the plugin host reads what it may see from Rust again (`emitSecretsChanged`):
  // this store never decides who can read a secret, so it names no consumer.
  async function write(run: () => Promise<void>): Promise<boolean> {
    if (get().busy) return false;
    set({ busy: true, actionError: null });
    try {
      await run();
      await emitSecretsChanged();
    } catch (e) {
      set({ busy: false, actionError: secretErrorText(e) });
      await get().refresh();
      return false;
    }
    set({ busy: false });
    await get().refresh();
    return true;
  }
  /** Opens the secret-entry window; resolves true when it did. */
  async function show(open: () => Promise<void>): Promise<boolean> {
    set({ actionError: null });
    try {
      await open();
      return true;
    } catch (e) {
      set({ actionError: secretErrorText(e) });
      return false;
    }
  }
  return {
    ids: [],
    entries: [],
    consumers: [],
    status: "idle",
    error: null,
    actionError: null,
    busy: false,

    refresh: async () => {
      const isNewest = askEntries();
      if (get().status !== "ready") set({ status: "loading", error: null });
      try {
        const { entries, consumers } = await client.listEntries();
        const ids = entries.map((e) => e.id);
        if (isNewest()) set({ ids, entries, consumers, status: "ready", error: null });
        // The Rust side has the document now, so a host that hydrated empty can fill its cache.
        await emitSecretsReady();
      } catch (e) {
        if (isNewest()) set({ status: "error", error: secretErrorText(e) });
      }
    },
    enter: (id) => show(() => client.openEntry(id)),
    openExport: () => show(() => client.openExport()),
    openImport: () => show(() => client.openImport()),
    entered: async () => {
      await emitSecretsChanged();
      await get().refresh();
    },
    widenAgent: (id) => write(() => client.widenAgent(id)),
    setAccess: (id, consumer, on) => write(() => client.setAccess(id, consumer, on)),
    remove: (id) => write(() => client.delete(id)),
  };
});
