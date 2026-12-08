# Note zoom

Decision: [ADR 2026-12-08](../docs/decisions/2026-12-08-zoom-note-text-by-pinch-cmd-scroll-and-a-status-bar-control-through-the-one-editor-zoom-setting.md). The note text zooms by pinch, Cmd/Ctrl + scroll and a status bar control, through the one setting `editor.zoom` (global, percent, 50 to 300, step 1).

## Behaviour

| Input                                  | Result                                                                            | Saved                 |
| -------------------------------------- | --------------------------------------------------------------------------------- | --------------------- |
| Trackpad pinch over a note             | Text zooms continuously, toward the pointer: start value times the pinch scale    | Once, after the pinch |
| Cmd/Ctrl + wheel over a note           | Each notch multiplies the value by `wheelFactor`, rounded to a whole percent      | Once, after the burst |
| Plain wheel                            | Scrolls the note (not claimed)                                                    | No                    |
| Cmd+=, Cmd+-, status bar `+` / `-`     | Next preset stop (`ZOOM_STEPS`) strictly above or below the value, from any value | At once               |
| Cmd+0, click on the status bar percent | 100%                                                                              | At once               |
| Preferences > Editor > Zoom            | Slider in steps of 1                                                              | As every setting      |

"After" is 300 ms with no new notch or pinch frame (`ZOOM_COMMIT_DELAY_MS`). A key or button during that window cancels the pending save and writes its own value, so a gesture and a key never write twice (during a live pinch the next `gesturechange` overrides a key press). Closing the window within the delay saves the pending value and waits for any zoom write still queued (`registerBeforeWindowClose`). A Preferences write or reset of the zoom during the delay replaces the gesture's draft, which is then not saved. A gesture that ends where it started writes nothing.

## Structure

- Value and bounds: `lib/zoom.ts` (`zoomByFactor`, `zoomInFrom`, `zoomOutFrom`).
- Write path: `hooks/zoom-api.ts` only (`writeZoom`, `previewZoom`, `commitZoom`); a preview is `previewSetting` in the settings store (memory and the cssVar binding, no disk write).
- Gestures: `hooks/use-zoom-gestures.ts`, shared with the image viewer and PDF reader; the note binds it on its scroller in `EditorPane`, active note only, no `scroll` handler. `lib/debounce.ts` times the commit.
- Reading position: `components/editor-area/note-zoom.ts`, the one helper for the gesture, key and button paths: it finds the shown editor in `liveEditorViews` and puts the line under the pointer (a position from `posAtCoords`; a key uses the first visible line) back at its screen offset after the reflow, in a microtask after CodeMirror's own measure cycle so its scroll anchoring cannot add a second delta; with no line box for the position it keeps the same fraction of the layout block.
- Control: `ZoomControl` with the `reset` middle, as `NoteZoomItem`, one entry of `FOOTER_ITEMS` (`footer-items.tsx`) with the counts: toggled by `statusbar.show-zoom` (default on) in the footer's right-click menu. The footer is the note page's; image and PDF pages have their own.

## Edge cases

- At a bound a key or gesture writes nothing; a pinch that ends where it started writes nothing.
- A preview never saved is replaced by the next write or a reload (the persisted value wins).
- A hand-edited or missing value reads as 100.
- Pinch and Cmd+scroll over a note no longer reach the webview's own zoom (as on image and PDF tabs).
- Not covered: zoom per tab, zoom of the sidebar, tab strip, panels, agent pane or status bar, plugin views, Bases tables, the graph.

## Real-window checks

- [ ] Rewrapping paragraphs and a focused note (key press, pinch): the line under the pointer stays under it, with no double jump.
- [ ] A trackpad pinch over a note zooms the text toward the pointer; the line under the pointer stays put.
- [ ] Cmd/Ctrl + wheel zooms the same way; a plain wheel scrolls.
- [ ] No scroll jump at 50% and 300%, with Line Width on Readable and on Full, and with KaTeX and Mermaid blocks above the reading position.
- [ ] Cmd+=, Cmd+- and the status bar buttons go to the next preset from any value (113 goes to 125 and 110); the percent and Cmd+0 return to 100.
- [ ] The status bar item shows on notes, not on image or PDF tabs, which keep their own control.
- [ ] Preferences > Editor > Zoom follows every change; the value survives a restart.
