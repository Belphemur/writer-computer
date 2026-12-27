// The two small pieces of state the server page and its dialogs share.
import { useCallback, useEffect, useRef, useState } from "react";

/** One value for each server (or Docker context), so what is known of one never touches another.
 *  `now` is the values as they are, for a click that comes before the render; `set(key, null)` takes
 *  a value away. */
export function useByKey<T>() {
  const [values, setValues] = useState<Readonly<Record<string, T>>>({});
  const now = useRef(values);
  const set = useCallback((key: string, value: T | null) => {
    const { [key]: was, ...others } = now.current;
    if (was === undefined && value === null) return;
    now.current = value === null ? others : { ...others, [key]: value };
    setValues(now.current);
  }, []);
  /** Takes away what is known of every other one: it is gone. */
  const keepOnly = (keys: readonly string[]) => {
    for (const key of Object.keys(now.current)) if (!keys.includes(key)) set(key, null);
  };
  return { values, now, set, keepOnly };
}

/** Whether the dialog that calls it is still open, for an answer that comes after it was closed. */
export function useIsOpen() {
  const open = useRef(true);
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);
  return useCallback(() => open.current, []);
}
