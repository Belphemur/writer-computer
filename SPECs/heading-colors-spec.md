---
title: Heading colors
---

# Heading colors

Per-level (H1–H6) colors for the note editor's headings, derived by default from the app's accent and overridable per level with a color picker. Built-in feature `heading-colors`; decided in [ADR 2026-11-30 "color editor headings from the accent"](docs/decisions/2026-11-30-color-editor-headings-from-the-accent-as-the-heading-colors-feature.md), which owns the why (options B–F included).

## Behaviour

- With the feature on and every level on `"auto"`, heading lines (`.cm-heading-line-1`…`-6`, from `src/components/editor-area/heading-decorations.ts`) are colored by a ramp: H1 is pure accent (`--accent`), each deeper level mixes toward the text color (`--fg-base`) — 100 / 85 / 70 / 55 / 40 / 25 percent of the accent.
- Both mix inputs are mode- and preset-aware vars, so light/dark flips, preset changes and accent edits recolor the headings with no JavaScript. The `#` marks keep their own muted color (`--pm-header-mark-color`).
- A level set to a hex overrides only that level, in both modes (the user's choice; `"auto"` remains mode-aware).

## One source of truth

The ramp percentages live in exactly one place: `apps/desktop/features/heading-colors/web/heading-colors.css`, keyed to a `:root[data-heading-colors]` attribute. The rules there are `color: var(--heading-color-N)`; nothing else in the repo may name `--heading-color-N` (a test enforces it).

The settings are six entries `heading-colors.h1`…`h6` in the feature's `settings.schema.json` fragment (category "Heading colors", type `color`, default `"auto"`, global scope). `"auto"` — the sentinel, or an absent key — means derived-from-accent; any other value is a hex override. The sentinel is documented in each entry's `$comment`.

## Lifecycle (off degrades by construction)

`web/apply.ts` (the activation module, one dynamic import from `web/index.ts`):

- **Activate**: registers its cleanup first (so a failure leaves nothing behind), sets `data-heading-colors` on `document.documentElement`, syncs the six overrides from the settings store, and subscribes through `ctx.subscribe` — an inline `--heading-color-N` on `:root` for a hex, `removeProperty` for `"auto"`. Inline style beats the attribute rules.
- **Deactivate** (kill switch, a crash, or a stop): the `ctx` disposal removes the attribute and all six inline vars. The stylesheet may stay loaded, but with the vars undefined `color: var(--heading-color-N)` is invalid at computed-value time and falls back to the inherited foreground — exactly the pre-feature look.

The kill switch is `features.heading-colors.enabled` in `shared/settings.schema.json` (category "Features"). No schema entry carries a `cssVar` binding: `applyCssVarBindings` would apply it regardless of the feature's state.

## Settings page

`settingsSection` (id `heading-colors.section`, order 47), one row per level: the settings engine's `ColorControl` (exported from `setting-control.tsx`, not copied), an "Auto" pill when a level is overridden, and a swatch preview of the derived color while a level is auto (resolved through a canvas; best-effort where that fails). Terse labels; one hint line.

## Test matrix

`features/heading-colors/tests/heading-colors-feature.test.tsx` (jsdom — `color-mix` is not resolvable there, so tests assert the attribute, the inline vars and the CSS text, never computed colors):

- registers and unregisters cleanly through the real loader; counts return to zero;
- kill switch off removes the page, the attribute and the inline vars;
- a hex override sets only its level's var; `"auto"` removes it; deactivate and re-activate work twice;
- a throwing activation is contained and leaves no attribute and no vars;
- the schema contract: the kill switch verbatim in the shared file, only it there; six `color` entries with the `"auto"` default, all `heading-colors.`-prefixed;
- the ramp lives only in the feature's CSS; no `src/` file imports the feature; `web/index.ts` stays import-light.
