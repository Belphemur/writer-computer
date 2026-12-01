// The window's close, web half: every trigger (Writer's X, the desktop's frame, the menu,
// Ctrl+W, Quit) reaches Rust's close request, which emits `window:close-requested` to this
// window; this runs every flusher of the registry (`lib/features/before-window-close.ts`), then
// destroys the window. The page's `beforeunload` runs the same registry.
import { flushThenDestroy } from "@/lib/close-window";
import { runBeforeWindowClose } from "@/lib/features/before-window-close";
import { destroyWindow } from "@/lib/tauri";

if (typeof window !== "undefined") {
  window.addEventListener("beforeunload", () => void runBeforeWindowClose());
}

let closing: Promise<void> | null = null;

/** The one close of this window's web half; a second request while one runs shares it. */
export function saveAndDestroyWindow(): Promise<void> {
  closing ??= flushThenDestroy(runBeforeWindowClose, destroyWindow).finally(() => {
    closing = null;
  });
  return closing;
}
