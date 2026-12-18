/** The folders whose `*.test.ts(x)` files the runner runs: `vite.config.ts` `test.include`, and
 *  the inventory test (`tests/dialog-inventory.test.ts`) that no test file lives outside them. */
export const TEST_INCLUDE = ["tests/**/*.test.{ts,tsx}", "features/*/tests/**/*.test.{ts,tsx}"];
