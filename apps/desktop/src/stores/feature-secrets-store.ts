// Feature secrets store, shared by Settings > Features and `ctx.secrets`. It holds which declared
// keys are set, never a value, and it neither reads nor writes one: a value is typed in the
// secret-entry window (`enter`) and read in Rust by the feature's own native code.
import { create } from "zustand";
import { tauriFeatureSecretsClient, type FeatureSecretsClient } from "@/lib/feature-secrets-client";

const messageOf = (e: unknown): string =>
  (e instanceof Error ? e.message : String(e)).replace(/^IO error:\s*/i, "");

interface FeatureSecretsState {
  /** Feature id -> declared keys that hold a value. */
  keysSet: Readonly<Record<string, readonly string[]>>;
  /** Feature id -> last failed read or write. */
  errors: Readonly<Record<string, string>>;
  busy: boolean;

  refresh: (id: string) => Promise<void>;
  /** Opens the secret-entry window for a declared key (Settings > Features, the Git token row).
   *  The value is typed and stored there; the opener hears `secret-entry:done` and refreshes. */
  enter: (id: string, key: string) => Promise<boolean>;
  remove: (id: string, key: string) => Promise<boolean>;
}

let client: FeatureSecretsClient = tauriFeatureSecretsClient;
/** Test seam. */
export function setFeatureSecretsClient(next: FeatureSecretsClient): void {
  client = next;
}

export const useFeatureSecretsStore = create<FeatureSecretsState>((set, get) => {
  const setError = (id: string, error: string | null) =>
    set((s) => {
      const { [id]: _, ...rest } = s.errors;
      return { errors: error === null ? rest : { ...rest, [id]: error } };
    });
  async function write(id: string, run: () => Promise<void>): Promise<boolean> {
    if (get().busy) return false;
    set({ busy: true });
    setError(id, null);
    let ok = true;
    try {
      await run();
    } catch (e) {
      ok = false;
      setError(id, messageOf(e));
    }
    set({ busy: false });
    await get().refresh(id);
    return ok;
  }
  return {
    keysSet: {},
    errors: {},
    busy: false,

    refresh: async (id) => {
      try {
        const keys = await client.keysSet(id);
        set((s) => ({ keysSet: { ...s.keysSet, [id]: keys } }));
      } catch (e) {
        setError(id, messageOf(e));
      }
    },
    enter: async (id, key) => {
      setError(id, null);
      try {
        await client.openEntry(id, key);
        return true;
      } catch (e) {
        setError(id, messageOf(e));
        return false;
      }
    },
    remove: (id, key) => write(id, () => client.delete(id, key)),
  };
});

/** What `ctx.secrets` is: the feature's own secrets, by declared key, and no value either way
 *  (a feature's web half cannot read its secret; its Rust half does, `features::secrets`). Rust
 *  refuses any key the manifest does not declare. */
export interface FeatureSecrets {
  /** The declared keys that hold a value. */
  keysSet(): Promise<string[]>;
  /** Opens the secret-entry window for a declared key; the value is typed and stored there. */
  openEntry(key: string): Promise<void>;
  /** Rejects when the delete failed (a key the manifest does not declare, a locked keychain). */
  delete(key: string): Promise<void>;
}

export function featureSecrets(id: string): FeatureSecrets {
  const store = useFeatureSecretsStore.getState;
  const orThrow = async (ok: Promise<boolean>) => {
    if (!(await ok)) throw new Error(store().errors[id] ?? `feature ${id}: secret delete failed`);
  };
  return {
    keysSet: () => client.keysSet(id),
    openEntry: (key) => client.openEntry(id, key),
    delete: (key) => orThrow(store().remove(id, key)),
  };
}
