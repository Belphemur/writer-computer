/** Work that goes one after the other per key (a chat, a server): what is asked second starts when the
 *  first is done, also when that one failed. Two keys never wait for each other. The queue belongs to
 *  the module that makes it, never to a component: what a closed one started is still waited for. */
export function keyedQueue<K>() {
  const tails = new Map<K, Promise<void>>();
  return {
    run: <T>(key: K, op: () => Promise<T>): Promise<T> => {
      const run = (tails.get(key) ?? Promise.resolve()).then(op);
      const tail = run.then(
        () => {},
        () => {},
      );
      tails.set(key, tail);
      void tail.then(() => {
        if (tails.get(key) === tail) tails.delete(key);
      });
      return run;
    },
    /** Test seam: what waits is forgotten. */
    clear: () => tails.clear(),
  };
}
