// Opt-in access to REAL third-party Obsidian plugin bundles for the few integration tests that load
// one (Dataview, LanguageTool, Excalidraw, ...). Tests never read the user's own vault or home:
// there is no default location. To run them, point the env var at a folder of bundles you
// downloaded (never a vault's `.obsidian/plugins`):
//
//   WRITER_TEST_OBSIDIAN_PLUGINS=/some/dir   # holds <plugin-id>/main.js and <plugin-id>/manifest.json
//
// Unset, or a bundle missing there, and the tests that need it are skipped, not failed, with the
// reason in the title. A root inside a `.obsidian` folder (a real vault) is refused outright.
//
// Use `describeRealPlugin` / `itRealPlugin`; they own the skip and its title.
import { existsSync } from "node:fs";
import process from "node:process";
import { join } from "node:path";
import { describe, it } from "vite-plus/test";

export const REAL_PLUGINS_ENV = "WRITER_TEST_OBSIDIAN_PLUGINS";

type Env = Record<string, string | undefined>;
export type RealPlugin =
  | { dir: string; title: (t: string) => string }
  | { dir: null; title: (t: string) => string };

/** Where bundle `id` is, or why the tests that need it skip. Touches the file system only when the
 * env var is set, and never under a `.obsidian` folder (throws before any `exists` call). */
export function resolveRealPlugin(
  id: string,
  env: Env = process.env,
  exists: (path: string) => boolean = existsSync,
): RealPlugin {
  const root = env[REAL_PLUGINS_ENV]?.trim();
  if (!root) return skipped(`set ${REAL_PLUGINS_ENV}`);
  if (root.split(/[\\/]/).includes(".obsidian")) {
    throw new Error(`${REAL_PLUGINS_ENV} must not point into a vault's .obsidian folder`);
  }
  const dir = join(root, id);
  if (!exists(join(dir, "main.js")) || !exists(join(dir, "manifest.json"))) {
    return skipped(`no ${id} bundle in ${REAL_PLUGINS_ENV}`);
  }
  return { dir, title: (t) => t };
}

function skipped(reason: string): RealPlugin {
  return { dir: null, title: (t) => `${t} [skipped: ${reason}]` };
}

/** `describe` that runs only when the bundle is there; `fn` gets its folder. */
export function describeRealPlugin(
  id: string,
  title: string,
  fn: (dir: string) => void,
  timeout?: number,
): void {
  const p = resolveRealPlugin(id);
  describe.skipIf(p.dir === null)(p.title(title), { timeout }, () => fn(p.dir ?? ""));
}

/** `it` that runs only when the bundle is there; `fn` gets its folder. */
export function itRealPlugin(
  id: string,
  title: string,
  fn: (dir: string) => unknown,
  timeout?: number,
): void {
  const p = resolveRealPlugin(id);
  it.skipIf(p.dir === null)(p.title(title), () => fn(p.dir ?? ""), timeout);
}
