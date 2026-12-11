# Tabs from other devices

Each device lists its open tabs in the vault, and the new-tab page offers the other devices' tabs to open here, like Chrome's "Tabs from other devices". On by default (the maintainer's follow-up overrides "off by default"). Decisions: [`docs/decisions/2026-11-30-keep-each-devices-open-tabs-in-its-own-file-in-the-vault.md`](../docs/decisions/2026-11-30-keep-each-devices-open-tabs-in-its-own-file-in-the-vault.md), amended by [`docs/decisions/2026-12-11-write-a-devices-open-tabs-only-when-they-change.md`](../docs/decisions/2026-12-11-write-a-devices-open-tabs-only-when-they-change.md) (write on change only, every device listed, pruned after 30 days). Issues: Belphemur/writer-computer#3, #53.

## Settings (global)

| Key                        | Default                  | Label           |
| -------------------------- | ------------------------ | --------------- |
| `workspace.sync-open-tabs` | `true`                   | Share Open Tabs |
| `workspace.device-name`    | `""` (the computer name) | Device Name     |

The device name is shared with the vault's other devices and its remote (it is in the list file, and in the `Writer-Device:` trailer of Git commits: one name per device). While `workspace.sync-open-tabs` is off nothing is written, read, created or listed. Turning it off deletes this device's own file (only that file, only if it exists); turning it on publishes the open tabs at once. The local restore (`workspace.restore-open-files`, `sessions.json` in the app data dir) is independent and unchanged.

## The file

`.writer/sessions/<device-id>.json` (`device_tabs::REL_DIR`), written only by the device whose id it is:

```json
{
  "version": 1,
  "device_id": "3f1c...",
  "device_name": "Laptop",
  "updated_at": 1764500000,
  "active": 0,
  "tabs": [{ "path": "Notes/Alpha.md", "title": "Alpha", "pinned": true }]
}
```

- `path`: vault-relative, forward slashes. Only tabs that name a file inside the vault are listed (no graph, settings, new tab, files outside). No note contents, ever.
- `active`: index into `tabs`, or absent. `pinned` is omitted when false.
- `updated_at`: unix seconds of the last change to the list, the name or the active tab. A save that would change nothing writes nothing, however old the file is. The one timing value, `pruneSecs`, is `shared/device-tabs.json`, read by Rust.
- At most 200 tabs, titles and names capped (200, 64 characters), control characters removed.
- Written atomically (temp file and rename) after the editor's debounced session save (500 ms).

## Device id and name

`src-tauri/src/device.rs`. The gate is Rust's: `sync-open-tabs` and the name are process-wide state fed from the settings (`device::apply_settings`), and `publish` and `list` read them, not anything a window sends. Turning sharing off deletes this device's own file for each open vault (the web listener) and also when a vault opens while sharing is off. The id is a random UUID in `<app data dir>/device-id`, made on first use, never in the vault, with the host name it was made on: a malformed file, or a host name that is not that one (the app data dir was copied or cloned to another machine), gets a new id and keeps the old one as `previous` in the id file (a third line). There is no special deletion: the old id's file is another device's file to `publish` and goes by the one prune rule below (never listed to its own device, which skips `previous`; kept while it is current, as a copied app dir's live file is). A read (`list`) never makes an id. A stable machine id (IOPlatformUUID, `/etc/machine-id`) would avoid the change on a rename: a follow-up, out of scope. The name is the setting, else the host name, else "Unknown device".

## Reading

`device_tabs_list` reads every `*.json` in the folder and returns every valid other device, newest first, plus the number of files skipped. The folder is reached by one function that refuses a symlinked `.writer` or `.writer/sessions` (writes, reads and the removal alike); nothing is read outside the vault. Another device's file is untrusted:

- the file name must be a valid id (letters, digits, `-`) equal to the inner `device_id`, `version` must be 1, a symlink or a file over 512 KB is skipped;
- each tab path must pass `vault_ops::rel_allowed` (no `..`, not absolute, no `.git`), else the tab is dropped and `active` follows its tab or is cleared;
- a file that does not parse is skipped, counted and logged as a count when the count changes (never its path or contents); other devices still list;
- `exists` per tab: the file is in this vault now, checked confined to the vault (a link out is not a file of the vault).

## Old devices

Every other device is listed, whatever its age; the group's relative time says when its tabs last changed. Deleting is separate, because it is destructive:

- **Pruned**: `publish` deletes another device's file only when BOTH its `updated_at` AND the file's local mtime are older than 30 days (`pruneSecs`). A clock that is behind, or a copy that arrived with a Git pull (which moves the mtime), never deletes a live device's file. Never the own file. A file that does not parse is left alone.

A device that comes back writes its file again; in Git the delete against that edit resolves to the edit, as for every file (no conflict), and the sync notice never names a device-id path (the file is kept, `restored` leaves it out).

Two windows on one vault publish to the same file (the device's own), so the last one wins; each change rewrites it from that window's tabs.

## UI

On the new-tab page, below the two actions: the section "Tabs from other devices" (hidden while the setting is off or no device has a tab). One group per device: its name and a relative time ("3 hours ago", `formatRelativeTime`), then its tabs by title. A tab opens through `link-activation` (`linkHandlers`): click in this tab, middle click and Cmd/Ctrl+click in a background tab. A tab whose file is not in this vault is greyed out, does nothing and says "Not in this vault" to assistive tech.

The list refreshes when the new-tab page mounts, when the vault or the setting or the device name changes (off hides it at once, on shows it), and on `device-tabs:changed`, which a Rust observer on the app's watcher emits when another device's file in `.writer/sessions/` changes (not this device's own, not temp files).

## Sync

`.writer/sessions/` is not in the managed `.gitignore` block, so the git feature syncs it. One file per device means no merge conflicts. A change under it alone never starts the commit cadence (core's `device_tabs::is_session_path`, asked by the git runtime), so a tab change alone makes no commit of its own; the files go in the next real commit, named "Open tabs" in its subject, and only when tabs actually changed (an idle open window writes nothing). Over Git, therefore, another device shows the tabs of this device's last commit. Add `.writer/sessions/` to your own `.gitignore` to keep tab lists local.

## Tests

- Rust (`device_tabs.rs`): publish and read by another device with exists and pinned flags; own file excluded; newest first; unchanged write never rewrites the file, even days later, and a change rewrites it with the new `updated_at`; no note contents and no temp file; off means no IO at all; corrupt, mismatched-id and non-device files; paths leaving the vault dropped with `active` following; a rename rewrites; a 2-day-old device is listed and kept; pruning needs both `updated_at` and mtime over 30 days (each alone is not enough), never the own file, a file that does not parse stays; `remove_own` deletes only the own file and makes nothing; a symlinked `.writer/sessions` or `.writer` refused (nothing written or read outside) and a link-out tab does not exist; the watcher filter. `device.rs`: name, the one name the git trailer uses, stable and repaired id, an id from another host replaced. `commands/device_tabs.rs`: a root that is not the window's is refused. Git: a sessions-only write leaves the cadence idle and rides along in the next commit named "Open tabs" (`features/git/rust/tests.rs`), the subject (`git/tests.rs`).
- jsdom (`tests/device-tabs.test.tsx`): snapshot to list, nothing sent while off, grouped list with name and relative time, greyed-out missing file with its reason, click, middle click and Cmd-click open here, hidden while off or empty, refresh on `device-tabs:changed`, the setting applied at once, `persistTabs` with restore off and sharing on (and the reverse), the listener (on publishes, off deletes the own file, a new name publishes, advancing time with no tab change sends nothing).
