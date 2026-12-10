/**
 * "Has this element come near the screen": one shared `IntersectionObserver` per transcript, so a
 * card that costs an IPC (the Changes card, the turn's commit) asks for its data when its turn is
 * scrolled to, not for every turn of a chat that was just opened. Without an observer (a test
 * environment) and without a provider, everything counts as seen.
 */
import { createContext, useContext, useEffect, useState } from "react";

export type Visibility = {
  /** Calls `onSeen` once, when `el` first comes near the viewport; returns the unwatch. */
  watch(el: Element, onSeen: () => void): () => void;
  /** Starts watching inside `root` (the scroller); returns the stop. */
  attach(root: Element): () => void;
};

const MARGIN = "600px 0px";

export function createVisibility(): Visibility {
  const callbacks = new Map<Element, () => void>();
  let observer: IntersectionObserver | null = null;
  let immediate = false;
  const unobserve = (el: Element) => {
    callbacks.delete(el);
    observer?.unobserve(el);
  };
  return {
    watch(el, onSeen) {
      if (immediate) {
        onSeen();
        return () => {};
      }
      callbacks.set(el, onSeen);
      observer?.observe(el);
      return () => unobserve(el);
    },
    attach(root) {
      if (typeof IntersectionObserver === "undefined") {
        // nothing to wait for: everything registered is seen
        immediate = true;
        for (const cb of callbacks.values()) cb();
        callbacks.clear();
        return () => {};
      }
      observer = new IntersectionObserver(
        (entries) => {
          for (const e of entries) {
            if (!e.isIntersecting) continue;
            const cb = callbacks.get(e.target);
            unobserve(e.target);
            cb?.();
          }
        },
        { root, rootMargin: MARGIN },
      );
      for (const el of callbacks.keys()) observer.observe(el);
      return () => {
        observer?.disconnect();
        observer = null;
      };
    },
  };
}

export const VisibilityContext = createContext<Visibility | null>(null);

/** `[seen, ref]`: `seen` is true once the element given to `ref` was near the viewport (always
 *  true outside a transcript). A callback ref, so an element that appears later is watched too. */
export function useSeen(): [boolean, (el: Element | null) => void] {
  const visibility = useContext(VisibilityContext);
  const [seen, setSeen] = useState(visibility === null);
  const [el, setEl] = useState<Element | null>(null);
  useEffect(() => {
    if (seen || !visibility || !el) return undefined;
    return visibility.watch(el, () => setSeen(true));
  }, [seen, visibility, el]);
  return [seen, setEl];
}
