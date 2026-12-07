// KaTeX's stylesheet lists each font three times (woff2, woff, ttf) and the bundler emits all
// three. WKWebView and WebKitGTK, the only webviews Writer runs in, read woff2, so this keeps the
// woff2 source and drops the other two before the CSS is processed. It fails the build if KaTeX's
// stylesheet stops matching that shape, so the fonts cannot silently come back.
import type { Plugin } from "vite";

const FALLBACK_SOURCES = /,url\([^)]*\.(?:woff|ttf)\) format\("(?:woff|truetype)"\)/g;
const LEFTOVER = /\.(?:woff|ttf)\)/;

/** The stylesheet with its woff and ttf sources removed; throws if the shape is not the known one. */
export function stripFallbackFonts(css: string): string {
  let count = 0;
  const out = css.replace(FALLBACK_SOURCES, () => {
    count++;
    return "";
  });
  if (count === 0 || LEFTOVER.test(out)) {
    throw new Error(
      "katex.min.css no longer lists its fonts as woff2, woff, ttf: update vite-katex-fonts.ts",
    );
  }
  return out;
}

export function katexWoff2Only(): Plugin {
  return {
    name: "katex-woff2-only",
    enforce: "pre",
    transform(code, id) {
      if (!id.split("?")[0]!.endsWith("katex/dist/katex.min.css")) return null;
      try {
        return { code: stripFallbackFonts(code), map: null };
      } catch (err) {
        this.error(err instanceof Error ? err.message : String(err));
      }
    },
  };
}
