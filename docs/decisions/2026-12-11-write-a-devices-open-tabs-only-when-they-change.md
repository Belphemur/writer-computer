---
status: accepted
date: 2026-12-11
decision-makers: Writer maintainers
---

# Write a device's open tabs only when they change: no heartbeat, every device listed, pruned after 30 days

## Context and Problem Statement

GitHub issue #53, "Open tabs too noisy": "We should avoid committing so often the opentabs, the updated at should only be updated when there is an actual changes of tabs opened, if there is no change, no need to commit it."

The 2026-11-30 ADR ([Keep each device's open tabs in its own file in the vault](2026-11-30-keep-each-devices-open-tabs-in-its-own-file-in-the-vault.md)) made `updated_at` mean "last seen": an open window ticks every 15 minutes and Rust rewrites an unchanged file once its `updated_at` is 15 minutes old. The heartbeat never starts a commit on its own, but the rewritten file rides along in the next real commit. So nearly every commit of an open vault carries an "Open tabs" change that is only a new timestamp.

The heartbeat existed to serve the rule "a device not seen for 1 hour is not listed". Once the heartbeat is gone, a device that keeps the same tabs open for an hour would drop off the list, so that rule has to change too.

## Decision

The maintainer chose, among "keep the 1-hour hide", "hide after 7 days" and this one:

- **`updated_at` is the time of the last change** to the list, the device name or the active tab. `publish` writes only when one of those differs from the file, whatever the file's age. There is no heartbeat: the web side drops its 15-minute timer, `heartbeatSecs` leaves `shared/device-tabs.json`, and `heartbeat_secs` leaves `device_tabs.rs`.
- **Every device is listed.** `list` no longer hides a device by age, and `staleSecs` / `stale_secs` go too. The list stays newest first, and each group already shows a relative time ("3 days ago"), which now reads as when that device's tabs last changed.
- **Another device's file is pruned after 30 days** (`pruneSecs` 2592000): `publish` deletes it only when BOTH its `updated_at` AND its local mtime are older than 30 days. The mtime guard keeps its role (a clock that is behind, or a copy a Git pull just brought, never deletes a live device's file); it uses the same 30 days, so there is one number. Never the own file, and a file that does not parse is left alone, as before.
- A missing own file is written on the next publish, as before.
- Git is unchanged: a change under `.writer/sessions/` alone never starts the commit cadence, and a real change rides along in the next commit named "Open tabs".

This supersedes the "Freshness" bullet, the heartbeat half of "Git and the heartbeat", and the "an idle device drops off after 1 hour" consequences of the 2026-11-30 ADR. The rest of that ADR stands.

## Consequences

- Good: a commit names "Open tabs" only when tabs actually changed on some device. An idle open window writes nothing.
- Good: a laptop closed for a day still shows its tabs on the other devices (it was hidden after an hour before).
- Bad: a retired device stays listed for up to 30 days, its relative time showing how old it is. Accepted.
- Bad: the list can no longer tell "open now" from "open with the same tabs for a week". Nothing used that distinction.
- Neutral: on iCloud or Syncthing, where the heartbeat did travel, behaviour is now the same as over Git.

## Implementation Plan

- `apps/desktop/shared/device-tabs.json`: only `pruneSecs: 2592000`, with the `$comment` kept accurate.
- `apps/desktop/src-tauri/src/device_tabs.rs`: drop `heartbeat_secs`, `stale_secs`, `is_stale` and the age term in `publish`'s unchanged check; `list` lists every valid other device; `prune` uses `prune_secs` for both `updated_at` and the mtime; module and function docs say so. Tests: an unchanged list is never rewritten, even days later; a changed tab rewrites with the new `updated_at`; a device 2 days old is listed; pruning needs both ages over 30 days (each alone is not enough); the own file is never pruned.
- `apps/desktop/src/lib/device-tabs.ts`: drop `HEARTBEAT_MS` and the interval; publish on change only. `apps/desktop/tests/device-tabs.test.tsx`: replace the heartbeat test with one that advancing time with no tab change sends nothing.
- `SPECs/device-tabs-spec.md`: `updated_at`, "Stale devices", the list paragraph, "Sync" and the test list follow this ADR.
- The 2026-11-30 ADR: a dated line in "More Information" pointing here (its status stays accepted; only the parts named above are replaced).

## Verification

- [ ] `cargo test device_tabs`, the git feature's sessions test, `vp test tests/device-tabs.test.tsx`, `vp check`, clippy and fmt green.
- [ ] No code or doc mentions a device-tabs heartbeat or a 1-hour hide (`grep -rn -i heartbeat` over device-tabs code and spec).
- [ ] An open vault left idle writes nothing to `.writer/sessions/`; opening a tab writes once.

## More Information

- Issue: Belphemur/writer-computer#53. Spec: [`SPECs/device-tabs-spec.md`](../../SPECs/device-tabs-spec.md).
