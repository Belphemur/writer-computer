// The one place KaTeX (and its stylesheet) is imported: it loads on the first formula a note
// shows, not at startup (SPECs/latex-math-spec.md "Lazy loading").
import { lazyLibrary } from "@/lib/lazy-library";

export const katexLibrary = lazyLibrary("katex", async () => {
  const [{ default: katex }] = await Promise.all([
    import("katex"),
    import("katex/dist/katex.min.css"),
  ]);
  return katex;
});
