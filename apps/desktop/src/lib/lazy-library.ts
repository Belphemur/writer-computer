// One cached dynamic import per heavy library, so it stays out of the startup chunk and loads
// on first use. `load()` shares a single promise; a failed load is logged (never the content that
// asked for it) and forgotten, so the next use retries. `loaded()` is the synchronous read for
// code on a paint path: the library once it is in, `null` before.
import { describeError, logger } from "@/lib/logger";

export interface LazyLibrary<T> {
  load(): Promise<T>;
  /** `load()` that reports a failure as a message (already logged) instead of throwing. */
  loadOrError(): Promise<{ lib: T; error?: undefined } | { lib?: undefined; error: string }>;
  loaded(): T | null;
}

export function lazyLibrary<T>(name: string, importer: () => Promise<T>): LazyLibrary<T> {
  let value: T | null = null;
  let pending: Promise<T> | null = null;
  const load = () => {
    pending ??= importer().then(
      (lib) => {
        value = lib;
        return lib;
      },
      (err: unknown) => {
        pending = null;
        logger.error("app", `${name} failed to load: ${describeError(err).message}`);
        throw err;
      },
    );
    return pending;
  };
  return {
    load,
    async loadOrError() {
      try {
        return { lib: await load() };
      } catch (err) {
        return { error: `${name} failed to load: ${describeError(err).message}` };
      }
    },
    loaded: () => value,
  };
}
