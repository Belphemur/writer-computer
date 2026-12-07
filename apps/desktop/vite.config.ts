import { defineConfig } from "vite-plus";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { staticAssets } from "./vite-static-assets";
import { katexWoff2Only } from "./vite-katex-fonts";
import { pdfjsAssets } from "./features/pdf/vite-assets";
import { excalidrawAssets } from "./features/excalidraw/vite-assets";

const host = process.env.TAURI_DEV_HOST;

// https://vite.dev/config/
export default defineConfig(async () => ({
  plugins: [
    react({
      jsxImportSource: "@welldone-software/why-did-you-render",
    }),
    tailwindcss(),
    katexWoff2Only(),
    staticAssets(excalidrawAssets()),
    staticAssets(pdfjsAssets()),
  ],
  build: {
    // Two pages: the app, and the secret-entry window (`secret-entry.html`), a page of its own that
    // loads no plugin host (ADR 2026-12-02, addendum 3).
    rollupOptions: {
      input: {
        index: new URL("./index.html", import.meta.url).pathname,
        "secret-entry": new URL("./secret-entry.html", import.meta.url).pathname,
      },
    },
  },
  // Workers are ES modules, matching `new Worker(url, { type: "module" })` and pdf.js's worker (the
  // default is a classic IIFE wrapper). A tidy-up, not a fix: the two formats differ only by the
  // wrapper. The safety net for a webview that refuses the worker is the inline layout fallback.
  worker: { format: "es" as const },
  resolve: {
    alias: {
      "@": new URL("./src", import.meta.url).pathname,
      "@shared": new URL("./shared", import.meta.url).pathname,
      "@tests": new URL("./tests", import.meta.url).pathname,
      "@features": new URL("./features", import.meta.url).pathname,
    },
  },
  test: {
    // Vitest v4 compatibility: preserve mock call history.
    // Remove after tests no longer rely on calls from setup or earlier tests.
    // https://viteplus.dev/guide/vitest-v5#remove-unneeded-compatibility-settings
    // https://vitest.dev/guide/migration/#clearmocks-is-enabled-by-default
    clearMocks: false,
    environment: "node",
    // Range geometry stubs for the per-file jsdom environments (see the file).
    setupFiles: ["tests/setup/jsdom-geometry.ts"],
    include: ["tests/**/*.test.{ts,tsx}", "features/*/tests/**/*.test.{ts,tsx}"],
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
  },
}));
