import { vi } from "vite-plus/test";

/**
 * For tests that import the real KaTeX or Pele. On a cold transform cache (every CI run) that first
 * import can take several seconds, past both the 5 s test timeout and `vi.waitFor`'s 1 s default.
 * Call `allowColdImports()` once at the top of the file and wait with `waitLoaded`.
 */
export function allowColdImports(): void {
  vi.setConfig({ testTimeout: 30_000 });
}

export const waitLoaded = <T>(check: () => T) => vi.waitFor(check, { timeout: 25_000 });
