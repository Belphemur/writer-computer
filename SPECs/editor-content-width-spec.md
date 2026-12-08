# Editor Line Width Spec

## Goal

The text column follows the screen and the type: a width in characters, not a fixed pixel measure,
so a big monitor or a larger Zoom gives longer lines instead of empty margins. (It replaced the
480–1600px `editor.content-width` slider, which itself replaced the two-state `appearance.editor-width`.)

## Behavior

Settings > Editor > **Line Width**:

- `readable` (default): 80 characters, about 730px at 16px (the old 734px column).
- `wide`: 120 characters.
- `full`: fills the pane; the side padding stays.
- `custom`: shows a **Characters** field (`editor.line-width-custom`, 40–240, whole numbers (`step: 1`), default 80). The field
  rounds and clamps on commit; hand-edited values clamp at apply time.

One character is 0.57em of the editor font size (`--writer-editor-font-size`, which already folds in
Font Size and Zoom; about the digit 0 of the default font), so the column grows with both. A pane
narrower than the column still fills the pane. Changes apply live through the settings side effect.

Everything that aligns to the note column reads the same width: the CodeMirror content (and so tables,
embeds, callouts, the document footer), the properties panel, the selection clip and the section rail's
anchor. Code files, the PDF, image and graph views are not text columns and keep their own layout.

## Implementation

- `shared/settings.schema.json`: `editor.line-width` (enum) and `editor.line-width-custom` (number with
  `min`/`max`, `showWhen: { key, equals }`, which `SettingRows` honors through `isShown` and Rust parses as
  `SettingCondition`).
- `lib/line-width.ts` (`lineWidthChars`): the one place that turns the settings into a count;
  `applyCssVarBindings` writes it to `--writer-editor-line-chars` on `:root`. `full` sets `--writer-editor-max-width: 100%` on `:root` instead, so no consumer branches.
- `App.css`: `--writer-editor-max-width = chars * 0.57 * font-size`; `--writer-editor-outer-width` adds the side
  padding. Only `prosemark-theme.css` and `editor-pane.tsx` read the outer width.
- `config.rs` `migrate_content_width`: a stored `editor.content-width` becomes `full` (1600px or more), `custom`
  (the same size in characters at the user's Font Size and Zoom; the mode is written after the count so a failed write retries) or nothing (734px), then the old key is dropped.

## Validation

`tests/line-width.test.ts` (schema, values, clamping, the one variable), `config.rs` migration tests,
`vp check`, `vp test`, `cargo test`, `cargo clippy`, `cargo fmt --check`.
