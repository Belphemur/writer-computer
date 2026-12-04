// The one handle the Search in base keybinding has on the active base tab's search field. The
// tab registers itself while it is active; the command (`../index.ts`) calls it. Tiny and
// import-free: it is part of the startup chunk (same shape as the PDF's `viewer-controller.ts`).
export interface SearchController {
  focus: () => void;
}

let current: SearchController | null = null;

/** Make `controller` the target of the search command until the returned function is called. */
export function registerSearch(controller: SearchController): () => void {
  current = controller;
  return () => {
    if (current === controller) current = null;
  };
}

export const activeSearch = (): SearchController | null => current;
