import { useCallback, useSyncExternalStore } from "react";
import { isPaneShown, watchPaneShown } from "@/lib/page-visibility";

/**
 * Is the page that holds `el` the one on screen? For a view that gets no `isActive` of its own: an
 * embed in a note, whose tab stays mounted while another is shown. Pass the element from a state
 * ref (`ref={setEl}`), so its slot is looked up once it is in the page; true before that and
 * outside any slot.
 */
export function usePaneShown(el: Element | null): boolean {
  const subscribe = useCallback(
    (changed: () => void) => (el ? watchPaneShown(el, changed) : () => {}),
    [el],
  );
  return useSyncExternalStore(subscribe, () => !el || isPaneShown(el));
}
