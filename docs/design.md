# Design rules

The layout and UI rules that keep the same bugs from coming back (a page drawn over the tab strip, a popup clipped, a white box on a dark canvas). Short and normative: each rule names the test that enforces it. A change that breaks a rule changes the rule and its test in the same commit, with a reason.

## 1. The window frame

- The window is one `h-screen w-screen` box (`src/components/app-layout.tsx`). Left to right: the sidebar column, the editor area, the open dock (the agent pane, the plugin pane), a full-height column.
- The tab strip, the sidebar toggle and the drag region float over the top `--chrome-bar-height` of the window (absolute, `z-30`..`z-50`). Nothing reserves that height by padding: use the token (`--chrome-bar-height`, `--chrome-drag-height`, `--chrome-control-*` in `src/App.css`).
- A dock ends the tab strip at its left edge; it never overlaps the editor area.
- A horizontal tab strip (editor tabs, agent chat tabs) is its own scroller and a plain vertical wheel over it scrolls it sideways (`useWheelScrollX`, `src/hooks/use-wheel-scroll-x.ts`, a non-passive listener; a mostly horizontal gesture, Ctrl/Cmd+wheel, a strip that does not overflow or one already at its end keep the default). Enforced by: `tests/wheel-scroll-x.test.ts`.
- What the platform draws in the title row is reserved by one function, `chromeInset()` in `src/lib/platform.ts` (the layouts and the tab strip read it through `useChromeInset`; nothing hard-codes a gap): macOS reserves 92px at the left for the traffic lights; Linux reserves the ☰ menu button at the left and, unless `appearance.native-decorations` is on, Writer's own minimize, maximize and close at the right. The widths are constants (`MENU_BUTTON`, `WINDOW_CONTROLS`) that the components draw with, so the reserved space is what they take. `WindowControls` and a drag strip are mounted once in `AppRoot` (`src/components/app-root.tsx`), outside the error boundary, so the window can be moved and closed on the crash screen and before startup resolves. Enforced by: `tests/chrome-inset.test.ts` (inset per OS, widths match the components), `tests/window-controls.test.tsx` (including Close on the error screen), `tests/app-menu-button.test.tsx`.
- Frame containers (the window root, the sidebar column and its wrappers, the editor area, `PageBody`, `html`, `body`, `#root`) use `overflow: clip` (`overflow-clip`), never `hidden`. A `hidden` box is still scrollable by script (`scrollIntoView`, `scrollTop`, focus), which drags the page under the chrome; a `clip` box cannot move. Enforced by: `tests/page-body-contract.test.tsx` ("frame containers are overflow: clip").

## 2. The page-kind contract

- Every page kind (note, graph, base, code file, plugin view, session changes, settings, ...) mounts in `PageBody` (`src/components/editor-area/page-body.tsx`): positioned, clipped, starting below the chrome bar. Enforced by: `tests/page-body-contract.test.tsx`.
- A page owns exactly one scroller (its root, `h-full overflow-y-auto`, or its editor's scroller). Frame boxes and ancestors never scroll.
- A page positions itself against `PageBody`, never the window: no `position: fixed`, no portal, no top padding for the chrome. Menus and popovers that must leave the body portal on purpose and are listed in that test's `OVERLAYS`, with the reason.
- A kept-alive page (`keepAlive`: its tab stays mounted while another is active) is hidden by `PageSlot`, the one owner of page visibility: `EditorArea` wraps every mounted tab in it, `relative z-10 h-full` while active, `absolute inset-0 invisible pointer-events-none` and `inert` while not, with every descendant forced hidden too (`**:invisible!`), because a child can set `visibility: visible` again and escape an inherited `hidden` (Excalidraw's footer did). A view never hides itself and never sets its own `z-10`, `invisible` or `aria-hidden`; its `isActive` is only for internals (pausing a worker, closing a search, re-sizing). Anything that asks whether a pane is drawn (`findEditorView`, focus on reveal) reads the slot's marker through `isPaneShown` and `focusOnReveal` in `src/lib/page-visibility.ts`, never a CSS class. The one named exception is the plugin-file tab (`features/obsidian-host`): host behaviour, not page visibility, it is `display: none` while inactive so a plugin sees a 0x0 view and pauses, as in Obsidian (`features/obsidian-host/tests/plugin-file-tab.test.tsx`). Enforced by: `tests/page-activation.test.tsx` (only the active page is drawn, in both orders and with a note between; the active slot is in flow) and `tests/page-slot-css.test.ts` (the slot's classes, `PAGE_SLOT_CLASS` in `src/lib/page-visibility.ts`, compiled through Tailwind: an inactive slot hides every descendant with `!important`). Each activation logs `page activate: kind=… tab=n of m mounted=… visible=…` (kinds only) at debug level (`WRITER_LOG=debug`).
- Adding a page kind: register it (`src/components/editor-area/page-kinds`), render inside `PageBody` and add nothing else to the frame. Built-in features follow `.agents/skills/writer-feature/SKILL.md`.

## 3. Scroll ownership

- Bringing an element into view inside a pane or page goes through `scrollIntoScroller` (`src/lib/scroll-into.ts`): it sets one scroller's `scrollTop` and touches nothing else. Never the DOM `scrollIntoView`, which scrolls every scrollable ancestor, `overflow: hidden` frames included. Enforced by: `tests/scroll-inventory.test.ts` (a raw DOM `.scrollIntoView(` fails; the allowlist is empty, any entry needs a reason), `tests/scroll-into.test.ts` (the helper), and per call site, for example `features/agent/tests/agent-session-changes.test.tsx` (the diff focus moves its own scroller and nothing above it).
- A page that is its own scroller passes it (`scroller: root.current`); a list inside a popup or a pane lets the helper find the nearest `auto`/`scroll` ancestor.
- CodeMirror: the `scrollIntoView: true` transaction flag and `EditorView.scrollIntoView(...)` only move the editor's scroller and are fine. Scroll handlers, margins and who owns the scroll container: [`docs/editor.md`](./editor.md).

## 4. Overlays, popovers and modals

What exists; do not add a layer.

How a dialog, a modal or a pending state behaves toward the user (one at a time per subject, repeated triggers, the way out when something is stuck) is in [`.agents/skills/writer-dialogs/SKILL.md`](../.agents/skills/writer-dialogs/SKILL.md).

- **Modal**: `ModalShell` (`src/components/modal-shell.tsx`): fixed backdrop and card, `z-50`, Escape, Tab trap, focus restore. No hand-written `aria-modal` or Tab trap. Enforced by: `tests/modal-inventory.test.ts`.
- **Full screen** of an editor widget (a Mermaid diagram, a table, an embedded drawing, an embedded chart): the one shell `openFullscreen` (`src/lib/fullscreen-overlay.ts`, imperative, for CodeMirror widgets): opaque panel (`--bg-base`) over a dimmed backdrop, header (title, the surface's action buttons, Close), Esc, backdrop press, focus captured and restored, one at a time, closed with its editor (`closeFullscreenWithEditor`). A surface is content in it and never builds its own backdrop, Esc or focus handling; the inventory allows `aria-modal` in the shell only. Enforced by: `tests/fullscreen-overlay.test.ts` (the shell) and `tests/modal-inventory.test.ts`; per surface, `tests/mermaid.test.ts`, `features/tables/tests/table-widget.test.ts`, `features/excalidraw/tests/drawing-fullscreen.test.tsx`, `features/charts/tests/chart-view.test.tsx`.
- **Popover under an anchor** (menus, pickers): `AnchoredPopover` (`src/components/editor-area/anchored-popover.tsx`): portalled to `document.body`, fixed, `z-50`.
- **Dropdown picker** (choose one value from a list: a model, a sort order, an enum setting): the one `Dropdown` (`src/components/dropdown/dropdown.tsx`), never a native `<select>`. A trigger (label and chevron) opens an `AnchoredPopover` with a search field, focused on open, over the options. Typing filters with the shared fuzzy ranking (`src/lib/search-rank.ts`, `filter.ts`), arrows/Home/End move, Enter picks, Esc closes and refocuses the trigger, Tab closes, a click outside closes; the current value is checked and scrolled into view through `scrollIntoScroller`. Options are `{value, label, detail?, group?, disabled?, badge?}`: `group` draws sticky headers (a provider, never a suffix on every row), `pinned` rows ("Chat's own") stay on top outside the filter, `freeEntry` offers `Use "<text>"` behind a validator (a custom model name). Its popup is `[data-dropdown-popup]`: `ModalShell` and `ToolbarMenu` leave its keys and presses alone. Enforced by: `tests/dropdown-inventory.test.ts` (a native `<select>` fails; the Obsidian shim's `DropdownComponent` is the plugin API and is not matched), `tests/dropdown.test.tsx` (filter, keys, pinned, free entry, groups, focus, current value in view). Left as their own pickers: the property `EnumSelect` (per-value icons, add value in place) and the Bases view switcher (per-row type icons, typeahead).
- **Plugin popups** (Obsidian Menu, EditorSuggest, input suggest): the one body-level `popup-layer` (`src/lib/popup-layer.ts`, `POPUP_LAYER_Z = 10000`, click-through, no transform or filter so `fixed` children anchor to the viewport). `trackPopup` keeps the popup inside the window. Enforced by: `features/obsidian-host/tests/obsidian-host-popups.test.ts`.
- **Tooltip for an ellipsed label** (tabs, chat rows): `useHoverTooltip` (`src/components/hover-tooltip.tsx`), the one hover tooltip: measured at hover time, shown only when truncated (or `always`), 500 ms delay then warm, in the popup layer, opaque `--bg-base`, `role="tooltip"` + `aria-describedby`, no native `title` next to it. Enforced by: `tests/hover-tooltip.test.tsx`, `tests/editor-tabs-tooltip.test.tsx`, `features/agent/tests/agent-chat-tabs-tooltip.test.tsx`.
- **Notice (toast)**: `showEditorNotice(message)` (`src/components/editor-area/editor-notice-store.ts`) is the one transient message; `EditorNoticeBanner` portals it to the body, fixed at the bottom centre, opaque (`--bg-base`), `NOTICE_Z` (`src/lib/popup-layer.ts`) above every other layer. No second toast. Enforced by: `tests/page-body-contract.test.tsx` (`OVERLAYS`).
- Tab strip `z-40`, toggle `z-50`, drag region `z-30`: the chrome sits above pages and below modals. A page never uses a z-index above its own content; if it needs to, it is an overlay and belongs in a list above.

## 5. Theme tokens and canvases

- Colours come from the theme variables (`--surface-*`, `--text-*`, `--border-color`, ...), never literals. Surfaces and text are `color-mix(... transparent)` so macOS vibrancy shows through: they are translucent. On Linux the window is opaque, so they sit on the theme's base colour.
- A canvas (graph, any `<canvas>`) cannot parse `color-mix()` and a translucent plate is see-through, so it resolves theme colours to opaque `rgb()` composited over the theme's base, with fallbacks: one resolver, `readCanvasColors` in `src/lib/canvas-colors.ts`, used by the graph (`features/graph/web/theme.ts`) and the charts (`features/charts/web/lib/theme.ts`). Never hand a raw token to a canvas. Enforced by: `tests/canvas-colors.test.ts` for the resolver; that a new canvas uses it is for review.
- Blur and plates of floating surfaces come from the tokens `--surface-blur*` and `--surface-plate-mix` / `--surface-plate-floor` (`src/App.css`), never a raw `backdrop-filter: blur(...)` or Tailwind `backdrop-blur-*`. Linux has no window vibrancy, so `:root[data-platform="linux"]` sets blur to `none`, the plates to 100% and the card tint's base (`--surface-card-base`) to the base colour, and every surface becomes opaque in that one place; the Translucent sliders are `platform: "macos"` settings and not listed on Linux. Enforced by: `tests/surface-blur-inventory.test.ts`.
- Every surface that draws content over another (a card on a page, a label plate) states its background: do not rely on a translucent parent.

## 6. Text selection

- The app is not selectable by default (`src/App.css`): chrome, rows and buttons do not catch a drag. Text a user reads and may copy (the agent pane, the Session changes tab, the PDF reader's scroller, any future reading surface) opts in with `data-selectable` on its root; buttons, tabs and icons inside stay non-selectable. Editors, inputs and plugin content are already selectable. Never a per-component `select-text` patch for a whole surface. Enforced by: `apps/desktop/tests/text-selection-contract.test.ts` (jsdom applies no CSS, so a selection test alone cannot catch it).

## 7. UI text

- Terse labels, sentence case, no explanatory prose; at most a one-line hint. Settings and panels: short label, a straightforward control, no paragraph. If a screen needs a paragraph, the screen is wrong ([`docs/soul.md`](./soul.md)).
- Shortcuts live in the keybinding registry and `docs/keyboard-shortcuts.md` (a test ties them).

## 8. Links

- Every clickable note, file, chat or URL reference behaves like a browser link (middle click and Cmd/Ctrl+click open a new tab and show it; Navigate back returns to the tab the link was in) through `src/lib/link-activation.ts`, never a hand-written `auxclick` or `button === 1`. Enforced by: `tests/link-activation-inventory.test.ts`. Spec: [`SPECs/link-activation-spec.md`](../SPECs/link-activation-spec.md).

## Checklist for a UI change

1. Does it mount in `PageBody` and own one scroller?
2. Does anything scroll by script? Use `scrollIntoScroller`.
3. Does a new container clip? `overflow-clip` if it is part of the frame.
4. A popup or modal? Use the existing one.
5. A colour on a canvas? Opaque.
6. Text people read and copy? `data-selectable` on its root.
7. Is the label as short as it can be?
