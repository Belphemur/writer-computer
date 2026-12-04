import { forwardRef, useDeferredValue, useEffect, useState } from "react";
import { SearchField } from "@/components/search-field";

/**
 * The search box of a base tab. The typed text stays in here, so a keystroke re-renders only the
 * field; the tab hears the deferred value (`onQuery`), which is what filters the view.
 */
export const SearchBox = forwardRef<
  HTMLInputElement,
  { onQuery: (query: string) => void; onLeave: () => void }
>(function SearchBox({ onQuery, onLeave }, ref) {
  const [raw, setRaw] = useState("");
  const deferred = useDeferredValue(raw);
  useEffect(() => onQuery(deferred), [deferred, onQuery]);
  return (
    <SearchField
      ref={ref}
      size="compact"
      data-base-search
      label="Search in this base"
      value={raw}
      onChange={setRaw}
      onLeave={onLeave}
      className="ml-2 block w-40 min-w-0 shrink"
    />
  );
});
