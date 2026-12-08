---
status: accepted
date: 2026-12-08
decision-makers: Writer maintainers
---

# Zoom note text by pinch, Cmd+scroll and a status bar control, through the one `editor.zoom` setting

## Context and Problem Statement

Note text zoom exists. It is the global setting `editor.zoom` (`shared/settings.schema.json`, percent, 50 to 300, step 5). `App.css` multiplies it into `--writer-editor-font-size` on top of `editor.font-size`, so only the note text scales; the sidebar, tab strip and status bar keep their size. Cmd+= and Cmd+- walk the preset ladder `ZOOM_STEPS` (`src/lib/zoom.ts`), and Cmd+0 returns to 100. Every path writes through `src/hooks/zoom-api.ts`.

The image viewer, the PDF reader and Excalidraw zoom differently. They respond to a trackpad pinch and to Cmd/Ctrl + wheel, zoom toward the pointer, and show a `−  percent  +` control. The image viewer and the PDF reader share `hooks/use-zoom-gestures.ts` (the gestures), `lib/viewer-zoom.ts` (step and wheel factor, percent) and `components/zoom-control.tsx` (the control) (ADRs [2026-11-18 images](2026-11-18-make-images-a-built-in-feature-with-a-rebuilt-zoomable-viewer.md), [2026-11-18 PDF](2026-11-18-read-pdfs-in-a-built-in-pdf-feature-rendered-with-pdf-js.md)). A note has none of that: no gesture, no control, only preset stops.

The maintainer asked for note zoom "like Excalidraw": a pinch and Cmd+scroll, an on-screen control, and continuous values.

## Decision Drivers

- **DRY first** (`.agents/skills/engineering-philosophy/SKILL.md`):
  - one source of truth for the zoom value (`editor.zoom`);
  - one gesture implementation for every zoomable surface;
  - one zoom control component;
  - one write path to the settings and one owner of the CSS binding.
- **No new mechanism for one case.** If something is missing (a live preview without a disk write), add it as a general capability of its owner, not as a zoom-only side channel.
- **The reading position holds.** Text reflows when it scales; the line the user is looking at must not jump.
- **A quiet interface** (`docs/soul.md`): the control takes no page space and never covers text.
- **No write per frame.** A pinch sends dozens of events a second; the setting is saved to disk once per gesture.

## Considered Options

**Gestures**

- G1. Reuse `useZoomGestures` on the note's scroller, with `scroll` left out so the wheel scrolls natively. **Chosen.**
- G2. A separate wheel and gesture listener in the editor. Rejected: it would be a second copy of the WebKit pinch handling and the wheel factor.

**Steps**

- S1. Continuous values for a pinch and Cmd+scroll; Cmd+=, Cmd+- and the `−`/`+` buttons go to the next preset stop from wherever the value is. **Chosen.** A key press stays predictable (110, 125, 150), while a gesture lands anywhere.
- S2. Continuous everywhere, with a fixed factor per key press. Rejected: the browser ladder is the familiar text zoom, and `tests/zoom.test.ts` pins it.

**Live value during a gesture**

- L1. A general `previewSetting(key, value)` in `stores/settings-store.ts`. It applies the value in memory and its side effects (the cssVar binding) without a disk write; `setSetting` then commits it. **Chosen.** One owner of the CSS binding, usable by any setting control that needs a draft (a range slider while it is dragged).
- L2. Write `--writer-editor-zoom` on the document directly during the pinch. Rejected: a second writer of a variable the settings store owns, and the two can disagree after a failed write.
- L3. `setSetting` on every event. Rejected: one disk write per frame.

**Control**

- C1. A status bar item in `document-footer.tsx` that reuses `ZoomControl`: `−  110%  +`, where a click on the percent returns to 100. Shown on note pages. **Chosen** by the maintainer.
- C2. The floating pill at the page's corner, as in the image viewer. Rejected: it covers note text.

## Decision Outcome

Chosen: G1 + S1 + L1 + C1.

### One zoom value

`editor.zoom` stays the only value and stays global (every note and every window).

- The schema's `step` goes from 5 to 1, so a pinch can land on any percent. The Preferences slider moves in steps of 1.
- `lib/zoom.ts` keeps the bounds, the ladder and `normalizeZoom`. It gains `zoomByFactor(current, factor)`: multiply, round to a whole percent, clamp.
- `zoomInFrom` and `zoomOutFrom` already return the next stop strictly above or below any value, so they serve S1 unchanged (a test covers a value between stops).

### One write path

`hooks/zoom-api.ts` stays the only code that changes the zoom. It gains:

- `previewZoom(value)`, which calls `previewSetting`;
- `commitZoom()`, which calls `setSetting` with the previewed value, once.

The keys, the palette commands, the buttons and the gestures all go through it.

### Settings store

`previewSetting(key, value)` is a general capability of the store:

- It sets the value in memory and runs `applySettingsSideEffects`, which drives the generic cssVar binding.
- It queues no write.
- A `setSetting` for the same key commits it and goes through the normal write queue and reconciliation.
- A preview that is never committed is replaced by the next `setSetting` or reload, and the persisted value wins. A test covers that.

### Gestures

The note page's scroller calls `useZoomGestures` with these handlers:

- `zoomBy(factor, anchor)` previews `zoomByFactor(current, factor)` and schedules the commit through `lib/debounce.ts`. That is a new, small, shared helper (trailing, cancellable, tested with fake timers): no shared debounce exists today (searched `src/lib` and `src/hooks`), and this is a general mechanism, not a zoom one. Moving the existing ad-hoc `setTimeout` debounces onto it is a `TODOS.md` item, not part of this change.
- `pinchStart` remembers the start value.
- `pinchTo(scale, anchor)` previews `start × scale`.
- The gesture end, or the debounce after the last wheel notch (about 300 ms), commits.

`scroll` is left out, so a plain wheel scrolls the note natively. On image and PDF tabs the hook is already bound to their own viewers; a note page binds it only on its own scroller, so the surfaces never share a listener.

### Reading position

The zoom changes only a CSS variable, so CodeMirror must re-measure. One helper in the note editor's zoom module keeps a document position at a screen offset:

- before applying a new zoom, take the position under the anchor (`posAtCoords`; for a key or a button, the first visible line) and its offset from the scroller's top;
- after the measure, scroll so that this position is at the same offset again (`EditorView.scrollIntoView(pos, { y: "start", yMargin })`).

That follows `docs/editor.md` (scroll ownership: `scrollIntoScroller` or CodeMirror's own effects, never the DOM `scrollIntoView`). Every path goes through this one helper.

### Control

`ZoomControl` gains a mode for a value with no Fit, so the middle button resets to 100 and shows the percent. It stays the one component; there is no second control.

- The note's status item is a core item in `document-footer.tsx`, next to the counts. It is shown on note pages only, because image and PDF tabs show their own control.
- Its label is the percent; its title reads "Reset zoom". There is no other new UI text.

### Shortcuts doc

`docs/keyboard-shortcuts.md` "Zoom" says: pinch or Cmd+scroll zooms the note text toward the pointer, and the status bar shows the zoom with `−`, `+` and a reset.

### Consequences

- Good:
  - notes, images and PDFs zoom the same way through the same hook;
  - a gesture costs one disk write;
  - range controls gain a draft path they can adopt later.
- Neutral: the slider moves in 1% steps.
- Bad: `previewSetting` is a second way into the store, so it must stay small and tested so it never becomes a write path. Cmd+scroll over a note no longer reaches the webview's own zoom, which is already the case on image and PDF tabs.

## Non-goals

- Zoom per tab or per note.
- Zooming the sidebar, the tab strip, panels, the agent pane or the status bar.
- Changing `editor.font-size`.
- A floating zoom pill on notes.
- Zoom in plugin views, Bases tables or the graph (they keep their own behaviour).
- Smooth animated zoom transitions.

## Implementation Plan

1. **`stores/settings-store.ts`:** add `previewSetting(key, value)`: an optimistic in-memory set plus `applySettingsSideEffects`, with no write. Tests in a new `tests/settings-store-preview.test.ts`:
   - a preview runs the cssVar binding and does not call `tauri.setSetting`;
   - a commit writes once;
   - an uncommitted preview is replaced by the persisted value on reconcile.
2. **`shared/settings.schema.json`:** `editor.zoom` `step` 1. Update the description to mention pinch and Cmd+scroll.
3. **`lib/zoom.ts`:** add `zoomByFactor`. Tests in `tests/zoom.test.ts`:
   - rounding to a whole percent;
   - the clamp at both bounds;
   - `zoomInFrom(113) === 125` and `zoomOutFrom(113) === 110`.
4. **`hooks/zoom-api.ts`:** add `previewZoom` and `commitZoom`. `zoomIn`, `zoomOut` and `resetZoom` keep writing through `writeZoom`. One debounce through the new `lib/debounce.ts` (with its own tests), plus a `TODOS.md` line for moving the existing ad-hoc timers onto it.
5. **Note editor:** bind `useZoomGestures` on the note page's scroller, enabled on note pages only. Add the reading-position helper (the anchor before, the scroll after the measure), used by the gesture and by the key and button paths. Tests with jsdom geometry (the existing `tests/helpers` setup):
   - a wheel with `ctrlKey` previews and commits once after the debounce (fake timers);
   - a pinch sequence commits once;
   - a plain wheel is not claimed.
6. **`components/zoom-control.tsx`:** a no-Fit mode, where the middle shows the percent and resets. Image and PDF uses are unchanged; their tests stay green.
7. **`components/editor-area/document-footer.tsx`:** the note zoom status item through `ZoomControl` and `zoom-api`. A test that the item shows on a note page, not on an image or PDF page; its buttons call `zoomOut`, `resetZoom` and `zoomIn`.
8. **Docs:**
   - `docs/keyboard-shortcuts.md` "Zoom";
   - `CHANGELOG.md` (the lead adds the line at land time);
   - a short spec `SPECs/note-zoom-spec.md` with the behaviour table and the real-window checks below, linked from `TODOS.md`.

Patterns to follow: one write path (`zoom-api.ts`); one gesture hook (`use-zoom-gestures.ts`); one control (`zoom-control.tsx`); the settings store as the only owner of cssVar bindings; CodeMirror scroll effects, never the DOM `scrollIntoView`.

Avoid:

- a second listener for `gesturestart` or ctrl+wheel;
- writing a CSS variable outside the settings store;
- a zoom branch inside a generic component (the no-Fit mode is a prop, not a check on the page kind);
- per-frame `setSetting`.

## Verification

- [ ] A trackpad pinch over a note zooms its text continuously toward the pointer. The line under the pointer stays put.
- [ ] Cmd/Ctrl + wheel over a note zooms the same way; a plain wheel still scrolls.
- [ ] One pinch or one burst of wheel notches writes the setting once (store test with fake timers; `tauri.setSetting` called once).
- [ ] Cmd+=, Cmd+- and the status bar's `−`/`+` go to the next preset stop from any value. Clicking the percent and Cmd+0 return to 100.
- [ ] The status bar zoom item shows on note pages only; image and PDF tabs keep their own control and gestures, unchanged.
- [ ] Preferences > Editor > Zoom follows every change, and the value survives a restart.
- [ ] `rg "gesturestart|ctrlKey.*wheel"` in `apps/desktop/src` and `features` finds only `use-zoom-gestures.ts`.
- [ ] `vp check` and `vp test run` are green.
- [ ] Real window (spec): no scroll jump at 50% and 300%, with Line Width set to Readable and to Full, and with KaTeX and Mermaid blocks above the reading position.

## More Information

- Related: [2026-11-18 images](2026-11-18-make-images-a-built-in-feature-with-a-rebuilt-zoomable-viewer.md) and [2026-11-18 PDF](2026-11-18-read-pdfs-in-a-built-in-pdf-feature-rendered-with-pdf-js.md), which own the shared zoom pieces. The Line Width setting (`editor.line-width`, in characters) scales with the zoom, so the line length stays the same while zooming.
- Revisit if per-tab zoom is asked for: the value would move from a global setting to tab state, behind the same `zoom-api.ts`.
