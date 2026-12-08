/** A trailing debounce: calling it runs `fn` once, `wait` ms after the last call (with `reset`
 *  false: `wait` ms after the first call of a burst, with the last arguments). `cancel` drops a
 *  pending run; `flush` runs it now and returns what `fn` returned. The one helper for "act once
 *  the input settles" (the clock is the global timer, so tests use fake timers); the Obsidian
 *  shim's `debounce` is an adapter over it. */
export interface Debounced<A extends unknown[], R = void> {
  (...args: A): void;
  cancel(): void;
  flush(): R | undefined;
}

export function debounce<A extends unknown[], R = void>(
  fn: (...args: A) => R,
  wait: number,
  { reset = true }: { reset?: boolean } = {},
): Debounced<A, R> {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let lastArgs: A | null = null;
  const run = (): R | undefined => {
    const args = lastArgs;
    timer = null;
    lastArgs = null;
    return args ? fn(...args) : undefined;
  };
  const debounced = ((...args: A) => {
    lastArgs = args;
    if (timer !== null && reset) {
      clearTimeout(timer);
      timer = null;
    }
    if (timer === null) timer = setTimeout(run, wait);
  }) as Debounced<A, R>;
  debounced.cancel = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    lastArgs = null;
  };
  debounced.flush = () => {
    if (timer === null) return undefined;
    clearTimeout(timer);
    return run();
  };
  return debounced;
}
