import { LruCache } from "@/lib/lru";
import { katexLibrary } from "./katex-loader";

const htmlCache = new LruCache<string>(200);

export interface MathRenderResult {
  html: string;
  error?: undefined;
}

export interface MathRenderError {
  html?: undefined;
  error: string;
}

// Synchronous once KaTeX is loaded: it renders to a markup string with no DOM or async work, and
// the cache makes repeat renders O(map lookup), so widgets paint in `toDOM` with no placeholder
// gap (see docs/editor.md). `null` means KaTeX is not loaded yet: show a placeholder and use
// `renderMathAsync`. The cache also answers before the library is in, which never happens in
// practice (an entry exists only after a render).
//
// `trust: false` (the KaTeX default) refuses `\href`, `\htmlClass`, and other
// commands that could smuggle attacker-controlled HTML/URLs out of documents
// that come from external sources (Obsidian vaults, repos). `throwOnError:
// false` renders soft errors as the raw source in KaTeX's error color; hard
// parse failures still throw and are surfaced as `{ error }`.
export function renderMath(
  formula: string,
  displayMode: boolean,
): MathRenderResult | MathRenderError | null {
  const key = (displayMode ? "D:" : "I:") + formula;
  const cached = htmlCache.get(key);
  if (cached !== undefined) return { html: cached };

  const katex = katexLibrary.loaded();
  if (!katex) return null;
  try {
    const html = katex.renderToString(formula, {
      displayMode,
      throwOnError: false,
      output: "html",
    });
    htmlCache.set(key, html);
    return { html };
  } catch (err) {
    return { error: err instanceof Error ? err.message : String(err) };
  }
}

/** Loads KaTeX first. A failed load is an `{ error }` (the loader logged it). */
export async function renderMathAsync(
  formula: string,
  displayMode: boolean,
): Promise<MathRenderResult | MathRenderError> {
  const { error } = await katexLibrary.loadOrError();
  return error === undefined ? renderMath(formula, displayMode)! : { error };
}

export function clearMathCache() {
  htmlCache.clear();
}
