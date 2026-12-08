import { ok, strictEqual } from "node:assert/strict";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const E2E_WORKSPACE = resolve(dirname(fileURLToPath(import.meta.url)), "../../../..");
const INITIAL_STACK = 'Custom Primary, Georgia, "Times New Roman", serif';
const SELECTED_STACK = 'Menlo, Georgia, "Times New Roman", serif';

describe("Settings font selects", function () {
  before(async function () {
    const workspaceRestored = await $('[data-sidebar-surface][data-workspace-open="true"]')
      .waitForExist({ timeout: 3_000 })
      .catch(() => false);
    if (!workspaceRestored) {
      await browser.execute(async (path) => {
        try {
          await window.__TAURI_INTERNALS__.invoke("open_workspace", { path });
          return null;
        } catch (error) {
          return error && error.message ? error.message : String(error);
        }
      }, E2E_WORKSPACE);
    }

    await browser.execute(async (value) => {
      try {
        await window.__TAURI_INTERNALS__.invoke("set_setting", {
          key: "fonts.mono",
          value,
          scope: "global",
        });
        return null;
      } catch (error) {
        return error && error.message ? error.message : String(error);
      }
    }, INITIAL_STACK);
    await browser.refresh();
    await $('button[aria-label="Hide sidebar"]').waitForExist({ timeout: 15_000 });
    await $('[data-sidebar-surface][data-workspace-open="true"]').waitForExist({ timeout: 15_000 });
  });

  async function pressCmd(key) {
    await browser.execute((pressedKey) => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: pressedKey,
          metaKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    }, key);
  }

  it("opens settings via the command palette", async function () {
    await pressCmd("p");
    const settingsCommand = await $('[cmdk-item][data-value="open-settings"]');
    await settingsCommand.waitForExist({ timeout: 5_000 });
    await settingsCommand.click();
    await $("[data-settings-panel]").waitForExist({ timeout: 5_000 });
  });

  it("renders one Typography section with searchable installed-font dropdowns", async function () {
    const typography = await $('//section[.//h2[normalize-space()="Typography"]]');
    await typography.waitForExist({ timeout: 5_000 });
    strictEqual((await $$('//section[.//h2[normalize-space()="Typography"]]')).length, 1);
    strictEqual((await $$('//section[.//h2[normalize-space()="Fonts"]]')).length, 0);

    const labels = ["UI font", "Editor font", "Code font"];
    // open each dropdown, wait for its own popup to list the installed families, close it again
    for (const label of labels) {
      await browser.waitUntil(
        () =>
          browser.execute((name) => {
            const trigger = document.querySelector(`button[data-dropdown-trigger="${name}"]`);
            return trigger instanceof HTMLButtonElement && !trigger.disabled;
          }, label),
        { timeout: 10_000, timeoutMsg: `${label} stayed disabled` },
      );
      await browser.execute((name) => {
        document.querySelector(`button[data-dropdown-trigger="${name}"]`).click();
      }, label);
      // React draws the popup after the click's script returns: wait for it
      let popupId = null;
      await browser.waitUntil(
        async () => {
          popupId = await browser.execute(
            (name) =>
              document
                .querySelector(`button[data-dropdown-trigger="${name}"]`)
                .getAttribute("aria-controls"),
            label,
          );
          return Boolean(popupId);
        },
        { timeout: 5_000, timeoutMsg: `${label} did not open its popup` },
      );
      let count = 0;
      await browser.waitUntil(
        async () => {
          count = await browser.execute(
            (id) => document.getElementById(id)?.querySelectorAll("[role=option]").length ?? 0,
            popupId,
          );
          return count > 20;
        },
        { timeout: 10_000, timeoutMsg: `${label} did not list installed families` },
      );
      await browser.execute((name) => {
        document.querySelector(`button[data-dropdown-trigger="${name}"]`).click();
      }, label);
    }

    strictEqual(await typography.$("input").isExisting(), false);
    strictEqual(await typography.$('button[aria-label^="Show Fonts"]').isExisting(), false);
    strictEqual(await $('[role="dialog"][aria-label="Installed fonts"]').isExisting(), false);
  });

  it("changes the primary family while preserving the stored fallback tail", async function () {
    const initialFamily = await browser.execute(() => {
      const trigger = document.querySelector('button[data-dropdown-trigger="Code font"]');
      return trigger instanceof HTMLButtonElement ? trigger.textContent?.trim() : null;
    });
    strictEqual(initialFamily, "Custom Primary");
    await browser.execute(() => {
      const trigger = document.querySelector('button[data-dropdown-trigger="Code font"]');
      if (!(trigger instanceof HTMLButtonElement)) throw new Error("font dropdown missing");
      trigger.click();
    });
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          Boolean(document.querySelector('[data-dropdown-popup] [data-dropdown-option="Menlo"]')),
        ),
      { timeout: 5_000, timeoutMsg: "Menlo is not listed" },
    );
    await browser.execute(() => {
      document.querySelector('[data-dropdown-popup] [data-dropdown-option="Menlo"]').click();
    });

    let cssVariable;
    await browser.waitUntil(
      async () => {
        cssVariable = await browser.execute(() =>
          getComputedStyle(document.documentElement).getPropertyValue("--mono-font"),
        );
        return cssVariable.includes("Menlo");
      },
      { timeout: 5_000, timeoutMsg: "--mono-font did not update to Menlo" },
    );

    let persisted;
    await browser.waitUntil(
      async () => {
        persisted = await browser.execute(async (key) => {
          try {
            return await window.__TAURI_INTERNALS__.invoke("get_setting", { key });
          } catch (error) {
            return `ERROR: ${error && error.message ? error.message : String(error)}`;
          }
        }, "fonts.mono");
        return persisted === SELECTED_STACK;
      },
      { timeout: 5_000, timeoutMsg: `font setting did not persist: ${persisted}` },
    );
    const selectedFamily = await browser.execute(() => {
      const trigger = document.querySelector('button[data-dropdown-trigger="Code font"]');
      return trigger instanceof HTMLButtonElement ? trigger.textContent?.trim() : null;
    });
    strictEqual(selectedFamily, "Menlo");
  });
});
