---
status: accepted
date: 2026-12-15
decision-makers: Writer maintainers
---

# A new-tab link open shows its tab, and Navigate back (or closing it) returns to the tab the link was in

This ADR supersedes in part [Open every link like a browser link through one link-activation module](2026-11-17-open-every-link-like-a-browser-link-through-one-link-activation-module.md): its gesture rows (middle click and `Cmd`/`Ctrl`+click open a new background tab). Everything else in it stays: one module (`src/lib/link-activation.ts`) with three bindings, URLs in the system browser, middle click on a tab closes it, the inventory test.

## Context and Problem Statement

On 2026-12-15 the maintainer asked: "when doing mouse middle click we should also put the tab into view directly, doing previous should send back to the previous opened tab". A background tab left the user on the source note with a new tab somewhere in the strip, and nothing led back once they went to it.

## Considered Options

- A. Every new-tab gesture shows its tab; the tab remembers where it came from, and Navigate back and closing it return there.
- B. Keep background tabs and only scroll the strip to them.
- C. Show the new tab, with no way back other than the strip.

## Decision Outcome

Chosen option: **A**, decided with the maintainer. Spec: [`SPECs/link-activation-spec.md`](../../SPECs/link-activation-spec.md).

### The maintainer's answers (2026-12-15)

1. **Switch to the new tab.** Middle click and `Cmd`/`Ctrl`+click open the new tab and show it at once; `Cmd`/`Ctrl`+`Shift`+click is the same thing. This replaces the "new background tab" rule on every surface.
2. **Navigate back returns to the opener.** Navigate back (`Cmd`+`[` on macOS, `Alt`+`ArrowLeft` elsewhere, the toolbar button, the mouse back button) on the new tab, when it has no history of its own, switches to the tab the link was clicked in. The new tab stays open.
3. **A note already open (A).** A new-tab gesture on a link to a note already open switches to that tab, and Navigate back there returns to the tab the gesture came from. The tab's own history is still there afterwards.
4. **Closing (B).** Closing a link-opened tab (`Cmd`+`W`, middle click on the tab, the close button) focuses the tab the link was in, when that tab is still open and the user has not switched to another tab since the open; otherwise the neighbour, as before.
5. **Every new tab (C).** Every way of opening a new tab from somewhere follows the middle-click rule: right-click "Open in new tab" (file tree, navigator, graph, chat history, project home) and the keyed page tabs (git History, merge, the Deleted and Conflicts rows) open right after the tab you were on, activated, with that tab as opener.

### Details decided in auto mode by the lead (review)

- Every new-tab gesture (middle click, `Cmd`/`Ctrl`(+`Shift`)+click, `Cmd`/`Ctrl`+`Enter`, the link menu's "Open link in new tab") opens right after the source tab (never inside the pinned group) and activates it; a note already open is not opened twice.
- The background intent is removed, not left unused. One background open stays, for one caller: the Obsidian plugin API's own `OpenViewState.active: false` (`openLinkText(..., newLeaf, { active: false })`, `leaf.openFile(file, { active: false })`), so plugins keep Obsidian's behaviour; `Keymap.isModEvent` is unchanged.
- The opener is kept by tab id. With the opener closed, Navigate back does what it does on an empty history (nothing) and the back button is disabled (`canNavigateBack`, one rule for the action and its buttons).
- The already-open case (answer 3) gets a transient back mark (`Tab.cameFrom`), the mirror of the forward mark: it comes before the tab's own back history, is used once (the jump back sets the forward mark on the source), and is dropped when the tab navigates or the focus leaves it any other way. Memory only. The permanent `opener` is only for tabs the gesture created.
- Navigate forward symmetry: after a jump back, Navigate forward on that tab returns to the tab it came from, while it is open and the focus has not left it (`Tab.returnTo`).
- A new-tab open from the new-tab page (a launcher tab: recent files, other devices' tabs) replaces the launcher, with no opener.
- Closing returns to the source while the focus has not left the closed tab, even after the user navigated inside it (navigating is not switching tabs): the close target (`Tab.closeTo`) is its own state, apart from the back mark, and goes only when the focus leaves the tab.
- Tabs a plugin opens by itself (a main-area leaf it makes: `syncMainTab`) are not gestures: appended at the end and shown, as before this decision, with no opener and no mark. They use the store's one "not a gesture" option (`TabOpenOptions.plugin`, whose other value is the plugin API's `active: false`); only the plugin store passes it. Settings, Tasks, the graph tab and keyed page tabs opened by the user keep the new placement.
- An open that waits on a resolve or a create (a wiki link, a missing note in the graph) uses the tab the gesture was made in (`from`, captured at the gesture): next to it, and activated only if that tab still has the focus; otherwise only revealed in the strip.
- The session file saves the opener because it saves the tab's history: a new optional `opener` field on each session tab, the index of the opener in the same list (ids do not survive a restart), absent in older files; a value that is not an index reads as none and never costs the rest of the file. Neither the opener nor the focus marks go into the device tabs file.
- External URLs, `#tag` pills (the search palette), unresolved wiki links (create, then open in the new tab) and middle click on a tab are otherwise unchanged; a middle-button `mousedown` on a link still calls `preventDefault()`.

### Details chosen by the implementing engineer (review)

- `LinkIntent` keeps its name `"new-tab-active"` beside `"current"` (a rename would touch files of another lane).
- The forward return comes before the tab's own forward history (it is the most recent step back).
- Closing a tab that a link focused (already open) also returns to the tab the link was in, not only a tab the link created (both get the close target).
- The "focus leaves the tab" rule is applied inside the store's own write path (its `set` runs every action's patch through `applyFocusRule`), so no action has to remember it and the drop is part of the same write.
- The plugin API's background open records no opener (it is not a gesture; the user never left the tab).
- A new tab whose file fails to load closes through the same close rule, so the focus goes back to the tab it came from.
- Chat targets open the chat in the agent pane and show it whatever the gesture; chat tabs have no Navigate back and get no opener.
- The table and drawing full screens close before any note opens from them (there is no background open left to keep them up for).
- A reopened closed tab keeps its opener while that tab is open, and comes back without focus marks; tabs whose opener was closed and reopened lose the relation (new id).
- Every keyed page tab the user opens through `openOrFocus` (Settings, Tasks, the graph included) follows the same placement and opener rule.

### Consequences

- Good: the user sees what they opened and has a one-key way back, everywhere a tab opens.
- Good: one store helper owns where a new tab goes, whether it shows and what it remembers (`placeNewTab`, `focusExistingTab` in `src/stores/editor-store.ts`).
- Bad: a reader who used middle click to queue several notes in the background now lands on each one; the plugin API keeps its background open.
- Neutral: the session file gains an optional field; older builds ignore it.

## More Information

Tests: `tests/link-activation.test.ts` (gesture table, bindings, the gesture source across a resolve), `tests/stores.test.ts` ("link opener", "new tabs and focus marks", session restore table), `tests/open-location-tab.test.ts`, `features/obsidian-host/tests/plugin-open-mode.test.ts`, `tests/link-activation-inventory.test.ts` (only the plugin adapter asks for a background open), and the Rust round trip in `commands/workspace.rs`.
