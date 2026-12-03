// Client for a built-in feature's secrets (Settings > Features and `ctx.secrets`). The scope check
// (the feature's manifest declares the key) is in Rust: `features::secrets`. Nothing here reads or
// writes a value, because the webview also runs community plugins: a value is typed in the
// secret-entry window (`openEntry`) and read in Rust, by the feature's own native code.
// Tests fake `FeatureSecretsClient`; the default uses Tauri's `invoke`.
import { invoke } from "@tauri-apps/api/core";

export interface FeatureSecretsClient {
  /** The feature's declared keys that hold a value. */
  keysSet(id: string): Promise<string[]>;
  delete(id: string, key: string): Promise<void>;
  /** Opens the secret-entry window for the declared key: the value is typed there and stored by
   *  Rust, never in this window. */
  openEntry(id: string, key: string): Promise<void>;
}

export const tauriFeatureSecretsClient: FeatureSecretsClient = {
  keysSet: (id) => invoke("feature_secret_keys_set", { id }),
  delete: (id, key) => invoke("feature_secret_delete", { id, key }),
  openEntry: (id, key) => invoke("feature_secret_entry_open", { id, key }),
};
