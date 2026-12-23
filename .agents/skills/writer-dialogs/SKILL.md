---
name: writer-dialogs
description: How anything that interrupts or holds the user behaves in Writer - native confirmations, modals, popovers and every pending state ("Loading…", "Starting…", "Stopping…"). One at a time per subject, repeated triggers do nothing, the answer is checked against the state now, and nothing waits on an event that may never come. Use before adding or changing a dialog, a modal, a confirmation, a close or stop path, or any click that starts something slow, and when reviewing one.
---

# Writer dialogs: one question, always answerable

This skill is the checklist for everything that stands between the user and what they asked for: a native confirmation, a modal, a popover that asks, and the pending states the interface shows while it waits. It was set by the maintainer on 2026-12-18, after a chat stuck on "Working" stacked one "Close chat" dialog per click and a saved chat opened with no feedback for seconds.

Apply `.agents/skills/engineering-philosophy/SKILL.md` first: this skill decides behaviour, that one decides structure. Which shell to build on is in `docs/design.md` section 4 ("Overlays, popovers and modals") and is not repeated here. An approval card that holds an agent's call follows `.agents/skills/writer-cards/SKILL.md`.

## The rules

1. **One at a time per subject.** While a question about a thing is in front of the user, nothing opens a second one about the same thing. A repeated trigger (a second click, a middle click, a shortcut, an event) returns the question that is already open. It never stacks a dialog and never runs the action.
   - Native dialogs go through the keyed wrappers in `src/lib/tauri.ts`: `confirmAction(message, title, key)` for a confirmation, `pickPath(key, options)` and `pickSavePath(key, options)` for the file pickers. The key names the subject (`close-chat:<chatId>`, `delete-secret:<id>`); a call while that key is open returns the open dialog's answer. Nothing else imports `@tauri-apps/plugin-dialog`.
   - A repeat while that key is open is answered "not asked" (`null`, for a confirmation and for a picker alike: never `false`, which is a real no) and runs nothing: only the first caller acts on the answer. A caller keeps no "already asking" set of its own; one with a branch that opens no dialog (a close of an idle chat) asks `isDialogOpen(key)` first, so a repeat waits out the open one whatever the state became.
   - Dialogs opened from Rust have no key yet (`commands/confirm.rs` for the secret and Always-allow confirmations, the updater's and the CLI install's info dialogs in `updater.rs` and `lib.rs`; plugin consent in `commands/plugins.rs` queues one at a time). When you touch one, give it the same one-per-subject guard on its side.
   - In-app modals are mounted from one piece of state, so a second open is the same modal.
2. **Only a person opens a native dialog.** A native dialog cannot be closed by code. Open one only from a direct gesture of the user, never from a timer, a watcher, a stream event or a retry loop.
3. **The answer is checked against the state now.** The thing may have changed while the question was open (the chat finished, the file moved, the tab closed). A yes does what the user meant on the current state; it does not ask again, and it does not act on something that is gone. A no changes nothing and allows asking later.
4. **Every way out works, whatever is stuck.** Close, Stop, Cancel and Escape never wait on something that may not come: a turn that never started, a process that does not answer, a lock, a signer. If the backend has nothing to stop or close, it says so and the interface finishes by itself.
5. **A click that starts something slow shows at once.** The tab opens, the row marks itself, a quiet line says "Loading…", before the work resolves. Repeated clicks while it runs are the same request: one load, one result.
6. **Every pending state has an owner that ends it on every path.** "Loading…", "Starting…", "Stopping…" and a spinner are set by one action, and that action clears them on success, on failure, on a rejected call, and on an answer of "nothing to do". A pending state that only an event can clear is a bug: events get lost.
7. **Never ask twice for what was approved.** A remembered approval means no dialog and no card, in every mode and on every route.
8. **No new layer.** Use the shells of `docs/design.md` section 4 (`ModalShell`, `AnchoredPopover`, `Dropdown`, the notice). Escape comes from the shell, never from a hand-written handler. `ModalShell` and `Dropdown` also restore focus; `AnchoredPopover` does not: its owner focuses the trigger when Escape closes it.
9. **Terse text.** The title names the action ("Close chat"). The body says what is true and what a yes does, in one line. No prose, no second sentence of reassurance.

## Before adding or changing one

- What is the subject, and what is its key?
- What else can trigger it while it is open? List the buttons, shortcuts and events, and test each.
- What can change while it is open, and what does a yes do then?
- If the thing it waits on never answers, how does the user get out?
- Which action owns each pending state, and where does it clear on failure?

## Tests every one needs

- A repeated trigger opens it once and runs the action once.
- A no leaves everything as it was and allows asking again.
- Two different subjects can each have theirs open.
- The state changed while it was open: a yes still does the right thing.
- A slow start: the pending state is set before the work resolves, and cleared when the work fails or rejects.
- A stuck backend: Close and Stop still finish.

The inventory tests keep the structure: `tests/modal-inventory.test.ts` for modals, and `tests/dialog-inventory.test.ts` for native dialogs (no import of `@tauri-apps/plugin-dialog` outside `src/lib/tauri.ts`).

## When reviewing

Refuse a change that:

- opens a dialog or modal without a key or a single mount;
- opens a native dialog from anything but a user gesture;
- clears a pending state only on an event;
- makes Close, Stop or Cancel wait for a turn, a process or a lock;
- starts slow work on a click with nothing on screen until it resolves;
- asks again for something already approved or already answered.
