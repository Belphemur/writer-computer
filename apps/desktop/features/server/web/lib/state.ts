// The two small pieces of state the server page and its dialogs share.
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";

/** One value for each server (or Docker context), so what is known of one never touches another.
 *  `now` is the values as they are, for a click that comes before the render; `set(key, null)` takes
 *  a value away. */
export function createByKey<T>() {
  const now: { current: Readonly<Record<string, T>> } = { current: {} };
  const listeners = new Set<() => void>();
  const set = (key: string, value: T | null) => {
    const { [key]: was, ...others } = now.current;
    if (was === undefined && value === null) return;
    now.current = value === null ? others : { ...others, [key]: value };
    for (const listener of listeners) listener();
  };
  /** Takes away what is known of every other one: it is gone. */
  const keepOnly = (keys: readonly string[]) => {
    for (const key of Object.keys(now.current)) if (!keys.includes(key)) set(key, null);
  };
  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => void listeners.delete(listener);
  };
  return { now, set, keepOnly, subscribe };
}

/** The values of the component itself, or those of `shared`, which outlive it. */
export function useByKey<T>(shared?: ReturnType<typeof createByKey<T>>) {
  const [own] = useState(() => createByKey<T>());
  const { now, set, keepOnly, subscribe } = shared ?? own;
  const values = useSyncExternalStore(subscribe, () => now.current);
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
