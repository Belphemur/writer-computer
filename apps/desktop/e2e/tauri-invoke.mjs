/**
 * The one way a spec calls a Tauri command from the page. WebdriverIO 10
 * runs a literal `async` function through W3C `execute/async` (there is no
 * `executeAsync`), resolving with its return value, so the function below
 * must stay a literal `async` arrow: a sync function returning a promise
 * would run through `execute/sync`, which cannot serialize it.
 *
 * Resolves `{ ok: true, value }` or `{ ok: false, error }`; never rejects.
 */
export async function invokeResult(cmd, args) {
  return browser.execute(
    async (c, a) => {
      try {
        const value = await window.__TAURI_INTERNALS__.invoke(c, a);
        return { ok: true, value };
      } catch (e) {
        return { ok: false, error: e && e.message ? e.message : String(e) };
      }
    },
    cmd,
    args,
  );
}

/** Like `invokeResult`, but returns the value and throws on a failed command. */
export async function invoke(cmd, args) {
  const result = await invokeResult(cmd, args);
  if (!result.ok) throw new Error(`${cmd} failed: ${result.error}`);
  return result.value;
}
