import { ok, strictEqual } from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { waitForAppMounted } from "../app-mounted.mjs";

// Smoke tests: prove the full E2E pipeline (cargo build with `e2e` feature →
// tauri-webdriver intermediary → embedded plugin → WKWebView → WebdriverIO)
// works end-to-end. Assertions are intentionally minimal — the goal is
// infrastructure validation, not feature coverage.
describe("Writer app", function () {
  it("mounts the React app", async function () {
    // App.tsx renders a fragment in both the welcome and editor branches, so
    // wait for any React-owned child under the static index.html root.
    await waitForAppMounted();
  });

  it("creates a file and writes hello world via the Tauri IPC bridge", async function () {
    // Wait for the React app to be mounted; the IPC bridge is reachable as
    // soon as the WebView's JS context is alive, but waiting for mount
    // matches what a real interaction would see.
    await waitForAppMounted();

    // Use a fresh temp directory so this test never touches the user's
    // recent workspaces or the dev install state.
    const workspace = mkdtempSync(join(tmpdir(), "writer-e2e-"));
    const filePath = join(workspace, "hello.md");
    const expectedContent = "hello world";

    try {
      // Drive the real Rust IPC commands from inside the WKWebView. Tauri v2
      // always exposes `window.__TAURI_INTERNALS__.invoke` as the low-level
      // bridge — the same primitive `@tauri-apps/api/core`'s `invoke` wraps —
      // regardless of the `withGlobalTauri` setting in tauri.conf.json.
      //
      // The IPC calls are async, and `execute/sync` cannot serialize a
      // Promise return value. WebdriverIO 10 runs a literal `async` function
      // through W3C `execute/async` and resolves with its return value: it
      // returns `null` on success or an error message string on failure.
      const error = await browser.execute(
        async (workspace, path, content) => {
          try {
            const { invoke } = window.__TAURI_INTERNALS__;
            // File commands only touch the window's workspace, so open the temp dir as one.
            await invoke("open_workspace", { path: workspace });
            await invoke("create_file", { path });
            await invoke("write_file", { path, content });
            return null;
          } catch (e) {
            return e && e.message ? e.message : String(e);
          }
        },
        workspace,
        filePath,
        expectedContent,
      );

      strictEqual(error, null, `IPC invoke failed: ${error}`);

      // Verify on the host filesystem that the IPC actually wrote the bytes: the body as sent,
      // under the two front matter keys Writer keeps on every note (on by default).
      const written = readFileSync(filePath, "utf-8");
      ok(written.endsWith(expectedContent), `the body is not the one sent: ${written}`);
      ok(
        /^---\n(?:.*\n)*?created_at: \S+\n(?:.*\n)*?---\n/.test(written) &&
          /\nupdated_at: \S+\n/.test(written),
        `created_at and updated_at are missing: ${written}`,
      );
    } finally {
      // Opening the workspace starts the managed-skills job on its own thread: the once-per-vault
      // migration while the vault install is off (the default), the sync while it is on. It can
      // outlast the test on a slow runner, so wait (under the 30 s WebDriver request timeout)
      // until the migration is recorded or a check-only sync has nothing left to write, then
      // close the workspace and delete it.
      await browser.execute(async (root) => {
        const { invoke } = window.__TAURI_INTERNALS__;
        const writes = new Set(["installed", "updated", "restored", "removed"]);
        const deadline = Date.now() + 20_000;
        while (Date.now() < deadline) {
          try {
            if ((await invoke("skills_migration")) != null) break;
            const report = await invoke("sync_managed_skills", { check: true });
            if (!report.outcomes.some((o) => writes.has(o.action))) break;
          } catch {
            break;
          }
          await new Promise((r) => setTimeout(r, 250));
        }
        await invoke("close_workspace", { root }).catch(() => {});
        return null;
      }, realpathSync(workspace));
      rmSync(workspace, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    }
  });
});
