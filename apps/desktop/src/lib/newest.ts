/** Questions about one subject that can be asked again before the first answer is in (a host that is
 *  away takes many seconds to say so): only the newest one counts, however late an older one
 *  answers. `ask(subject)` returns what says whether that question still is the newest. */
export function newestQuestion<K = void>(): (subject: K) => () => boolean {
  const newest = new Map<K, symbol>();
  return (subject) => {
    const mine = Symbol();
    newest.set(subject, mine);
    return () => newest.get(subject) === mine;
  };
}
