// Inventory guard (SPECs/link-activation-spec.md section 4): the middle button and `auxclick`
// for a link live in `src/lib/link-activation.ts` only. Tabs are not links: they close on a
// middle click and keep their own handler.
import { readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { DESKTOP, sourceFiles } from "./helpers/import-graph";

const ALLOWED = new Set([
  "src/lib/link-activation.ts",
  "src/components/editor-area/editor-tabs.tsx",
  "features/agent/web/components/chat-tabs.tsx",
]);
const FORBIDDEN = /button\s*[!=]==?\s*1\b|onAuxClick|["']auxclick["']/;

// Direct tab-opening calls: only the store, its API wrapper, the module, and the two adapters that
// take an intent from the module (Bases cells, the Obsidian host's workspace) may make them. A click
// handler opens a note through `openPath` / `activateLink` / the bindings instead.
const OPEN_ALLOWED = new Set([
  "src/lib/link-activation.ts",
  "src/hooks/editor-api.ts",
  "src/stores/editor-store.ts",
  "features/obsidian-host/web/stores/plugins-store.ts",
]);
const DIRECT_OPEN = /\b(openFileInNewTab|openFileFromLink|navigateToFile)\(/;

// A background tab open is not a gesture any more (SPECs/link-activation-spec.md, 2026-12-15):
// only the Obsidian plugin API asks for one (`OpenViewState.active: false`). The adapter that maps
// it, the module and the store may spell it; the plugin host's own `views.ts` passes Obsidian's
// flag on to that adapter. Anything else asking for a background open brings the old rule back.
// The plugin store's "not a gesture" marker (`TabOpenOptions.plugin`) is the same rule.
const BACKGROUND_OPEN =
  /\bbackground:\s*true\b|\bactivate:\s*false\b|\bplugin:\s*["'](background|main-tab)["']/;
const BACKGROUND_ALLOWED = new Set([
  "src/lib/link-activation.ts",
  "src/stores/editor-store.ts",
  "features/obsidian-host/web/stores/plugins-store.ts",
  "features/obsidian-host/web/host/api/views.ts",
]);

// The system browser opens through `openExternal` only, which is the one caller of the Rust
// command `open_external_url` (`openExternalUrl`); no file imports the opener plugin's `openUrl` or
// `openPath` (they would start `xdg-open` with the AppImage's environment, issue #4; only
// `revealItemInDir` is used). The allowed schemes are
// `EXTERNAL_PROTOCOLS` (`src/lib/external-url.ts`) only. The Obsidian plugin host's own
// sanitiser allowlists (they also admit `tel:` and data images, a different rule: what may be
// rendered, not what may be opened) are the exceptions.
const OPEN_URL =
  /import\s*\{[^}]*\bopen(Url|Path)\b[^}]*\}\s*from\s*["']@tauri-apps\/plugin-opener["']/;
// the core wrapper (`lib/tauri.ts`), reached as `tauri.openExternalUrl` or a named import of it
// (the Obsidian host has an unrelated function of the same name)
const OPEN_EXTERNAL_URL =
  /\btauri\.openExternalUrl\b|import\s*\{[^}]*\bopenExternalUrl\b[^}]*\}\s*from\s*["'](@\/lib\/tauri|\.\.?\/[^"']*\/tauri)["']/;
const EXTERNAL_URL_CALLERS = new Set(["src/lib/link-activation.ts", "src/lib/tauri.ts"]);
// A scheme list in code: a quoted `mailto:` or `mailto` in a regex alternation.
const SCHEME_LIST = /["']mailto:?["']|\|mailto\b|\bmailto\|/i;
const SCHEME_ALLOWED = new Set([
  "src/lib/external-url.ts",
  // `mailto:` is exempt from the same-origin rule there: a use of one scheme, not a list.
  "features/obsidian-host/web/host/node/external-links.ts",
  "features/obsidian-host/web/plugin-browser/link-action.ts",
  "features/obsidian-host/web/plugin-browser/render-readme.ts",
  "features/obsidian-host/web/host/api/markdown-render.ts",
]);

// The `[[...]]` grammar lives in `src/lib/wiki-links.ts` (`isWikiLink`, `wikiLinkInner`,
// `parseWikiLink`, `wikiLinkScanner`, `matchWikiLinkAtStart`, `WIKI_SUGGEST_TRIGGER`). A regex that
// spells the brackets elsewhere is a re-parse. Kept on purpose: the table cell's Lezer inline
// parser (it scans characters, escapes included) writes none; the Obsidian host's `[[` mentions
// are in comments or strings. Any new entry here needs a reason.
const BRACKET_REGEX = /\\\[\\\[|startsWith\(["']\[\[["']\)|endsWith\(["']\]\]["']\)/;
const BRACKET_ALLOWED = new Set(["src/lib/wiki-links.ts"]);

describe("link activation inventory", () => {
  const files = [...sourceFiles(join(DESKTOP, "src")), ...sourceFiles(join(DESKTOP, "features"))];

  it("scans the source folders", () => {
    expect(files.length).toBeGreaterThan(300);
  });

  it("no file hand-writes middle-button or auxclick handling for a link", () => {
    const offenders = files
      .map((f) => relative(DESKTOP, f))
      .filter((f) => !ALLOWED.has(f) && !f.includes("/tests/"))
      .filter((f) => FORBIDDEN.test(readFileSync(join(DESKTOP, f), "utf8")));
    expect(offenders, "use linkHandlers, bindLinkActivation or linkActivationExtension").toEqual(
      [],
    );
  });

  it("no file opens a note in a tab directly from a click handler: use openPath or the bindings", () => {
    const offenders = files
      .map((f) => relative(DESKTOP, f))
      .filter((f) => !OPEN_ALLOWED.has(f) && !f.includes("/tests/"))
      .filter((f) => DIRECT_OPEN.test(readFileSync(join(DESKTOP, f), "utf8")));
    expect(offenders).toEqual([]);
  });

  const offending = (re: RegExp, allowed: Set<string>) =>
    files
      .map((f) => relative(DESKTOP, f))
      .filter((f) => !allowed.has(f) && !f.includes("/tests/"))
      .filter((f) => re.test(readFileSync(join(DESKTOP, f), "utf8")));

  it("no file asks for a background tab: only the plugin API's adapter does", () => {
    expect(offending(BACKGROUND_OPEN, BACKGROUND_ALLOWED)).toEqual([]);
  });

  it("no file opens a URL itself: use openExternal", () => {
    expect(offending(OPEN_URL, new Set())).toEqual([]);
    expect(offending(OPEN_EXTERNAL_URL, EXTERNAL_URL_CALLERS)).toEqual([]);
  });

  it("no file spells the external scheme list: use EXTERNAL_PROTOCOLS", () => {
    expect(offending(SCHEME_LIST, SCHEME_ALLOWED)).toEqual([]);
  });

  it("no file re-parses the [[ ]] brackets: use lib/wiki-links.ts", () => {
    expect(offending(BRACKET_REGEX, BRACKET_ALLOWED)).toEqual([]);
  });
});
