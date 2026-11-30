---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers
---

# Color editor headings from the accent, overridable per level, as the built-in feature heading-colors

## Context and Problem Statement

The app's identity color is the accent (`theme.light.accent` / `theme.dark.accent`, pushed to `--accent` on `:root`, presets in `shared/themes/`). Every structural element participates in it except headings: the editor's `.cm-heading-line-1`…`-6` lines (per-level font scales, bold, no color) inherit plain `--fg-base`. The user asked (2026-11-30) for a feature that colors headings, by default derived from the accent, with a per-level (H1–H6) color picker "like we already have" (the settings engine's swatch + hex control).

The pieces already exist and should be reused, not rebuilt: the settings engine's schema fragments (merged into the contract on both sides with zero shared-file edits), the `settingsSection` contribution point (the feature's own Settings page, `lib/features/settings-sections.ts`), the settings engine's `SettingControl` (the one color control), and the `color-mix(in srgb, var(--accent) X%, var(--fg-base))` ramp pattern that `mermaid-canvas.css` already uses for its chart series.

## Decision Drivers

- **Off must degrade** (`.agents/skills/writer-feature/SKILL.md`): kill switch off (or a crash, or not being set up) leaves headings byte-for-byte as today. No core file may need to know the feature exists.
- The derivation lives in **one place** and reacts live to accent, preset and light/dark flips with no JS re-derivation.
- The default must read at every level and in both modes without per-mode settings of its own.
- No new dependency; no Rust half (nothing here touches the backend).

## Considered Options

- A. **Chosen** — TS-only feature `heading-colors`: the ramp is a CSS rule keyed to a `:root[data-heading-colors]` attribute; JS only flips the attribute and writes/removes per-level inline overrides.
- B. Flat: all six levels exactly `--accent`. Rejected: deep headings as loud as the title, a wall of saturated text.
- C. Hue rotation per level. Rejected: unpredictable with arbitrary accents (a yellow accent rotates into greens no preset designer chose) and mode-blind.
- D. JS computes the derived hexes (subscribing to the theme keys). Rejected: the ramp would exist in JS and in every future consumer; theme flips need re-derivation.
- E. Core CSS rules + settings-engine `cssVar` bindings (`applyCssVarBindings`). Rejected: `applyCssVarBindings` runs regardless of the feature's enabled state, so a stale value would color headings with the feature off — off-must-degrade fails; and the rules put feature knowledge in core CSS.
- F. Per-mode override pairs (light + dark hex per level, like the accent itself). Rejected for v1: 12 pickers for marginal benefit; the derived default already adapts per mode. Revisit if users ask.

## Decision Outcome

Chosen: **A**, with the user (2026-11-30).

### The derivation (the default, one source of truth: the feature's CSS)

H1 is pure accent; each deeper level mixes toward the text color, ramp percentages **100 / 85 / 70 / 55 / 40 / 25** (`color-mix(in srgb, var(--accent) P%, var(--fg-base))`). Both mix inputs are mode-aware vars, so the ramp adapts to light, dark and every preset for free. Percentages live only in the feature's CSS file.

```css
:root[data-heading-colors] {
  --heading-color-1: var(--accent);
  --heading-color-2: color-mix(in srgb, var(--accent) 85%, var(--fg-base));
  /* ... 70, 55, 40 ... */
  --heading-color-6: color-mix(in srgb, var(--accent) 25%, var(--fg-base));
}
.cm-editor .cm-heading-line-1 {
  color: var(--heading-color-1);
}
/* ... one rule per level ... */
```

### The lifecycle (off degrades by construction)

- **Activate** (`onStartup`): set `data-heading-colors` on `document.documentElement`, then subscribe to the settings store (`ctx.subscribe`) and sync the six overrides.
- **Per-level setting**: `heading-colors.h1`…`h6` (type `color`, default `"auto"`, global scope). `"auto"` (or absent) → `removeProperty("--heading-color-N")` so the CSS ramp shows; an explicit hex → `root.style.setProperty` (inline style beats the attribute rule).
- **Deactivate** (kill switch, crash, or feature toggle): remove the attribute and all six inline vars. The stylesheet stays loaded but every rule is var-driven: with the vars undefined, `color: var(--heading-color-1)` is invalid at computed-value time and `color` falls back to its inherited value — plain foreground, exactly today. No core CSS, editor, or `theme.ts` edit exists to go stale.

### The Settings page

`settingsSection` (order 47, after `icons` at 46), rows H1–H6 reusing the settings engine's color control (export the existing `ColorControl` from `setting-control.tsx` rather than duplicating it), each with an "Auto" reset (`resetSetting`) whose swatch previews the derived color (`getComputedStyle` on the level's var; best-effort where `color-mix` is unsupported). Terse labels; no prose. The generated fragment rows never render (`featuresWithOwnPage`), so the `"auto"` sentinel never reaches the generic color control.

### Consequences

- Good: the ramp is data in CSS, readable and tweakable in one file; theme/preset/mode changes recolor headings with zero JS; off is total by construction.
- Good: zero shared-file edits beyond the kill-switch line the contract test prints.
- Bad: an explicit hex applies to both light and dark (the user's choice; `auto` remains mode-aware). Revisit as F if asked.
- Bad: the ramp percentages are chosen before being seen in a real window; they are constants in one CSS file, expected to be tuned in the "Check in a real window" pass.

## Implementation Plan

- **Create** `apps/desktop/features/heading-colors/`: `feature.json` (id `heading-colors`, on by default, `activation: ["onStartup"]`, memory low, empty `rust`), `settings.schema.json` (six entries `heading-colors.h1`…`h6`, category "Heading colors", type `color`, default `"auto"`, `$comment` documenting the sentinel), `web/index.ts` (import-light: manifest + `settingsSection` contribution with a dynamic-import page; `activate` does one dynamic import of the apply module), `web/heading-colors.css` (the ramp + six rules, above), `web/apply.ts` (attribute + overrides + `ctx.subscribe` sync + dispose), `web/components/heading-colors-section.tsx` (the page, reusing `ColorControl` exported from `@/components/settings-panel/setting-control.tsx`), `tests/` per the writer-feature skill (register/unregister counts return to zero, kill switch removes page + attribute + vars, override set/remove, failing-contribution containment, contract: manifest ids = definition ids, fragment keys prefixed `heading-colors.`, no core import of the feature).
- **Edit** `apps/desktop/shared/settings.schema.json`: only the kill switch `features.heading-colors.enabled` (category "Features"), verbatim as the Rust contract test prints it; no restart sentence (TS-only feature). `cargo test` picks the fragment up through `features::settings_fragments` with no Rust edit; if a count test in `config.rs` fails, update it as the test directs.
- **No edits** to editor code, `prosemark-theme.css`, `theme.ts`, `settings-store.ts`, or any registry in `src/lib/features/`.
- **Watch-outs**: the `#` heading marks keep their own muted color (`--pm-header-mark-color`) and are untouched; `vp` runs from `apps/desktop` (`pnpm exec vp …`); `web/index.ts` must stay import-light (a startup-graph test pins it).
- **Docs in the same change**: `SPECs/heading-colors-spec.md` (new, linked from the TODOS item), `CHANGELOG.md` (one user-visible line), `TODOS.md` (item naming the feature id, linked to this ADR), this ADR's index row. No `CLAUDE.md` feature-line change (not a new kind of thing), no shortcut (no keybinding).
- **Pattern to follow**: `features/tables/` (TS-only reference) and `features/spellcheck/` (settings fragment + own Settings page); `.agents/skills/writer-feature/SKILL.md` steps 1–6 for a TS-only feature.

## Verification

- [ ] `vp check` and `vp test` green from `apps/desktop`; `cargo test && cargo fmt --check && cargo clippy` green from `apps/desktop/src-tauri`.
- [ ] Feature on, all auto: `:root` carries `data-heading-colors`; headings colored by the ramp; changing the accent (Settings > Appearance) recolors headings live with no reload.
- [ ] Feature off (Settings > Features): page gone, attribute gone, inline vars gone, headings plain foreground.
- [ ] Per-level: setting H3 to a hex colors only H3; "Auto" returns it to the ramp.
- [ ] Both modes and a non-default preset (a yellow accent included) look readable in a real window — the one check jsdom cannot do.

## More Information

- 2026-11-30 (implementation): the "no Rust half" premise lost to the settings-fragment contract — `contract_tests.rs` fails a fragment without a Rust registry entry (Rust merges fragments through `settings_fragments()` over the registry), so the shipped form is an inert `Feature` registration (manifest + fragment, no commands, no capability file, trait defaults for the hooks) plus the standard two-line mount, and the router line in `AGENTS.md`/`CLAUDE.md` now names it. Reviewer-verified as the smallest legal form.
- Related: `2026-11-17-build-first-party-features-as-built-in-plugins-...` (the feature shape), `2026-11-20-let-features-cooperate-through-owned-points-optional-services-and-rare-requires.md` (this feature cooperates with nothing; it only consumes `--accent`/`--fg-base`, tokens core already publishes), `2026-11-20-start-and-stop-features-live-through-an-owning-scope-with-leak-guardrails.md` (web-half lifetime via `ctx`).
- Spec: `SPECs/heading-colors-spec.md`.
