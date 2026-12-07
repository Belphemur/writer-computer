// KaTeX and Pele stay out of the startup chunk, but the first note with a formula or diagram
// should not wait for them: once the app is idle after first paint, fetch both. One call from
// `main.tsx`; a failed load is logged by the loaders and retried when a widget asks.
import { katexLibrary } from "./katex-loader";
import { peleLibrary } from "./pele-loader";

const IDLE_TIMEOUT_MS = 3000;
const FALLBACK_DELAY_MS = 1500;

export function warmEditorLibraries(): void {
  const warm = () => {
    void katexLibrary.loadOrError();
    void peleLibrary.loadOrError();
  };
  // WKWebView lacks `requestIdleCallback` before Safari 18.
  if (typeof window.requestIdleCallback === "function") {
    window.requestIdleCallback(warm, { timeout: IDLE_TIMEOUT_MS });
  } else setTimeout(warm, FALLBACK_DELAY_MS);
}
