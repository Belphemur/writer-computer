/**
 * Waits until the React app has mounted. App.tsx renders a fragment in both
 * the welcome and editor branches, so any child under a `#root` counts.
 *
 * `$$`, not `$`: WebdriverIO 10 searches deeply and throws a StrictSelectorError
 * when a selector matches several elements, and the plugin iframes carry their
 * own `#root`, so `$("#root > *")` resolves to more than one.
 */
export async function waitForAppMounted(timeout = 15_000) {
  await browser.waitUntil(async () => (await $$("#root > *")).length > 0, {
    timeout,
    timeoutMsg: "the React app did not mount",
  });
}
