import { useEffect } from "react";
import { onSecretEntryDone } from "@/stores/secrets-store";

/** Calls `onDone` when the secret-entry window stored a value (it tells a name and a flag, never the
 *  value): the page reads its list again. `onDone` must keep its identity between renders. */
export function useSecretEntryDone(onDone: () => void) {
  useEffect(() => {
    let off: (() => void) | null = null;
    let gone = false;
    onSecretEntryDone(onDone).then(
      (un) => (gone ? un() : (off = un)),
      () => {},
    );
    return () => {
      gone = true;
      off?.();
    };
  }, [onDone]);
}
