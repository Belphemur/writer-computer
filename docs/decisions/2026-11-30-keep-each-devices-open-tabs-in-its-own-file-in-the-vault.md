---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers
---

# Keep each device's open tabs in its own file in the vault, listed on the new-tab page like Chrome's "Tabs from other devices"

## Context and Problem Statement

GitHub issue #3: open tabs live in the app data dir (`sessions.json`, keyed by vault path) and restore only on the machine that wrote them, so a Git-synced vault opened on a second machine shows none of the first one's tabs. The issue offers two shapes: sync the session so every device restores the same tabs, or expose a clear setting.

The maintainer decided: "Settings, off by default, we could also see what device has what tab opened, actually that's better keeping tab open list per device and be able to open a tab from another device in the current device, like Chrome and Firefox have."

So not one shared session (two devices would overwrite each other, and a restore would clobber what you just opened), but a list per device that other devices can read and open from.

Follow-up decisions by the maintainer, the same day, after review: **the setting is ON by default** (this overrides "off by default" above and in the first version of this ADR), turning it off deletes this device's own list, and "a long time is one hour": a device not seen for an hour drops off the list and its file is pruned, so an open device keeps its file fresh with a heartbeat.

## Decision Drivers

- Syncing tools (Git, iCloud, Syncthing) must never see a conflict: one writer per file.
- Privacy: no note contents, no paths in logs; off means nothing is written and nothing is read.
- DRY > SOLID > KISS: reuse the `.writer/` conventions (`property_types::writer_dir`, `plugins::write_atomic`, `vault_ops::rel_allowed`), the app's one watcher, the one link-activation path.
- The machine's own restore (`sessions.json`, `workspace.restore-open-files`) keeps working untouched.

## Considered Options

- A. **Chosen**: each device writes only `.writer/sessions/<device-id>.json`; the new-tab page lists the other devices' tabs.
- B. One shared `.writer/session.json` restored on open. Rejected: two writers on one file means sync conflicts, last-writer-wins tab loss, and opening a vault would replace the tabs you came to use.
- C. Put the list in the existing app-data `sessions.json`. Rejected: it never leaves the machine, which is the bug.
- D. Merge the other devices' tabs into the local session on open. Rejected: surprising (tabs appear you did not open), and the maintainer asked for Chrome's model: you choose to open one.
- E. A feature (`features/<id>/`) with its own manifest, kill switch and bindings. Rejected for now: it is a settings flag, two commands and one list in core surfaces (session save, the new-tab page); a feature's overhead (manifest, capability, specta bindings) buys nothing here.

## Decision Outcome

Chosen: **A**, with the maintainer (2026-11-30).

- **File**: `.writer/sessions/<device-id>.json` = `{ version: 1, device_id, device_name, updated_at, active, tabs: [{ path, title, pinned }] }`. Paths are vault-relative; there are no note contents (a test pins it). Written atomically (`plugins::write_atomic`), skipped when the list, the active index and the name are unchanged (so `updated_at` means "last changed", and a quiet device costs no write and no sync commit).
- **Device id**: a random UUID in `<app data dir>/device-id`, never the vault, so two machines on one vault have two ids. **Name**: setting `workspace.device-name`, the hostname when blank.
- **Setting**: `workspace.sync-open-tabs`, global, **default on** (overrides the first decision, "off by default"), label "Share Open Tabs"; its description says the list syncs with the vault and so a Git remote sees it. Off: Rust returns before any IO (no id made, no folder made, no read), the web side sends nothing. **Turning it off deletes this device's own file** (`device_tabs_remove_own`, only `<own-id>.json`, only if it exists, only on the on-to-off change, from one settings listener, never from the session save). Turning it on publishes the tabs open now.
- **Freshness ("a long time is one hour")**: `updated_at` is when the device was last seen. `list` (with `now` injected) hides a device not seen for 1 hour (a future `updated_at` counts as now). Hiding and deleting are separate (decided in auto mode, review): `publish` prunes another device's file only when its `updated_at` is older than 24 hours AND the file's local mtime is older than 1 hour, so clock skew and a heartbeat that arrived with a Git pull never delete a live device's file; a file that does not parse is left alone. An open window beats every 15 minutes (`HEARTBEAT_MS`): Rust rewrites an unchanged file only once its `updated_at` is 15 minutes old.
- **Git and the heartbeat**: a change under `.writer/sessions/` alone never starts the commit cadence (`runtime::written` asks core's `device_tabs::is_session_path`, the way chat notes ask `agent::api::is_chat_note`; git hard-codes no folder), so the heartbeat makes no commit of its own (decided in auto mode, review: no extra commits; over Git another device shows the tabs of the last commit, and an idle device can drop off the list after 1 hour until it commits): the files ride along in the next real commit (or a close/exit flush), named "Open tabs" in the subject, never a device id. A pruned file and a device that comes back: the sync already resolves a delete against an edit to the edit, for every file (`git/merge.rs` "Delete against edit", `git/sync.rs`, tests `delete_against_edit_keeps_the_edit`), so a returning device's file is never a conflict; the sync's `restored` notice leaves session paths out, so no notice names a device-id path.
- **Rust is the gate, one name** (decided in auto mode, review): `sync-open-tabs` and the name are process-wide state fed from the settings; `publish` and `list` read them, not a per-window value. Off applies in every window, deletes this device's own file for the open vault, and a vault that opens while sharing is off has any own file removed.
- **One device identity**: `src-tauri/src/device.rs` owns the host name, "the setting `workspace.device-name`, else the host name" and the id. The Git `Writer-Device:` trailer uses it too (`git/device.rs` delegates), so a device has one name; the name is shared with the vault's other devices and its remote (the setting's description says so). The id file also records the host name it was made on and is regenerated when that differs (an app data dir copied to another machine must not share one id); the old id is kept as `previous` and its file goes by the one prune rule (no second deletion rule); `list` never makes an id and skips `previous`. A stable machine id is a follow-up, out of scope.
- **Off races a publish**: one process-wide lock around `publish` and `remove_own`, and `publish` checks the gate again under it, so a publish that started before the off can never write after it.
- **Symlinks**: the folder is reached in one function (`device_tabs::dir`) that refuses any symlink on `.writer` or `.writer/sessions`, for `publish`, `list` and `remove_own` alike; a tab's "exists" is checked confined to the vault, so a link out is not a file of this vault.
- **Trust**: the other devices' files are untrusted input. On read the file name must be a valid id equal to the inner `device_id`, size is capped, every path is re-checked lexically (`vault_ops::rel_allowed`: no `..`, no absolute path, no `.git`), names and titles are stripped of control characters and capped. An unreadable file is skipped, counted and logged without its path; the rest still list.
- **UI**: "Tabs from other devices" on the new-tab page (the browser model), grouped by device with the name and a relative time, newest first. A click opens the file through `link-activation` (`linkHandlers`, so middle click and Cmd/Ctrl+click open a background tab). A tab whose file is not in this vault is greyed out and inert. The section renders nothing while off or empty.
- **Refresh**: a Rust observer on the app's one watcher (`watcher::observe_paths`, the `icons` pattern, `commands/device_tabs.rs::watch`) filters the folder, leaves out this device's own file and temp files, and emits `device-tabs:changed`; the list store follows that event while the list is shown. No path rule lives in TypeScript.
- **Git sync**: `.writer/sessions/` is **not** in the managed ignore block, so the git feature commits and syncs it. That is the point: a tab list only helps other devices if it travels, and one file per device cannot conflict. The cost is a commit when a device's tab list changes (the sync cadence batches these); users who want it local only can add `.writer/sessions/` to their `.gitignore`. The index and sidebar already skip the hidden `.writer` folder.
- **Where the logic lives**: `src-tauri/src/device_tabs.rs` (Tauri-free: id, name, publish, list), glue `commands/device_tabs.rs` (`device_tabs_publish`, `device_tabs_list`, both `async` over `commands::blocking`); web `lib/device-tabs.ts` (snapshot to list, link target), `stores/device-tabs-store.ts`, `components/editor-area/device-tabs-list.tsx`. The write rides the existing debounced tab observation: `persistTabs` (`lib/session.ts`) fans out explicitly to the local restore and to `shareDeviceTabs` as siblings, each behind its own setting. `device_tabs_publish` takes the root and refuses one that is not the window's current root.

## Consequences

- Good: no sync conflicts by construction; the local restore is unchanged; off by default; no new dependency.
- Good: the list works across Git, iCloud and Syncthing alike.
- Good: retired devices vanish by themselves after an hour (list) and are pruned from the vault.
- Bad: on by default means a vault synced to a remote carries a device name and note paths (titles) in `.writer/sessions/`; the setting's description says so and off deletes the file (history keeps what a remote already has).
- Bad: a laptop closed for more than an hour is not listed until it is opened again. Accepted by the maintainer.
- Neutral: the device file changes every 15 minutes while open, but never starts a commit.
- Neutral: titles are the tab titles at write time (file names for most kinds), not live note titles.

## Verification

- [ ] `cargo test device_tabs`, `vp test tests/device-tabs.test.tsx`, `vp check`, clippy and fmt green.
- [ ] Two real vault copies or two machines: the setting on in both, open tabs in one, the list on the other's new-tab page shows them under the first device's name; a click opens here, a middle click opens a background tab; delete a note, its row greys out.
- [ ] Setting off: this device's file is deleted and nothing is written; on again publishes at once.
- [ ] A device closed for an hour drops off the other's list.
- [ ] A Git-synced vault: the file travels and the list refreshes after a sync.

## More Information

- Spec: [`SPECs/device-tabs-spec.md`](../../SPECs/device-tabs-spec.md). Issue: Belphemur/writer-computer#3.
- Related: `2026-11-18-sync-vaults-with-a-built-in-git-feature` family (what is synced), `SPECs/link-activation-spec.md`.
- 2026-12-11: the heartbeat, the 1-hour hide and the 24-hour prune are replaced by [Write a device's open tabs only when they change](2026-12-11-write-a-devices-open-tabs-only-when-they-change.md) (issue #53); the rest of this record stands.

Superseded in part by [`2026-12-15-new-tab-link-opens-activate-and-navigate-back-returns-to-the-opener`](2026-12-15-new-tab-link-opens-activate-and-navigate-back-returns-to-the-opener.md) (2026-12-15): middle click and `Cmd`/`Ctrl`+click now open a new tab and show it, instead of a background tab.
