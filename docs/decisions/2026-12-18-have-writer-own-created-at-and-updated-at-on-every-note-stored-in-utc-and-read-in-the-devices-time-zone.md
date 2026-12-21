---
status: accepted
date: 2026-12-18
decision-makers: Writer maintainers
---

# Have Writer own `created_at` and `updated_at` on every note, stored in UTC and read in the device's time zone

## Context and Problem Statement

The maintainer's vault keeps an `updated_at` property on every note (826 of the sample vault's notes carry it, 809 carry `created_at`, `SPECs/properties-panel-spec.md:86`). Today it is a date with no time, and it is kept by a rule in the vault's `AGENTS.md` that every agent has to follow. Nothing covers an edit made in the app itself, a value is only as good as the last agent's discipline, and "updated this week" views in Bases cannot tell morning from evening.

Writer has three other sources for "when was this note last changed", and none of them works when several devices share one vault:

- the file's mtime (`files.mtime`, `file.mtime` in Bases) is reset by every clone, pull and sync, per device;
- git history is consistent across clones, but a commit is a batch, link rewrites and moves also touch files, a per-file history walk is slow (`Repo::log` walks the whole history per call), and it needs the git feature;
- the SQLite index is a per-device cache rebuilt from the files.

The value has to live in the file. The question is who writes it, in what form, and how every reader agrees on the time zone.

## Decision Drivers

- Several devices open the same vault, synced by Writer's git. They must agree on the value and never fight over it.
- The files are the source of truth; the index is a rebuildable cache (ADR 2026-11-15, the vault index).
- One owner for each fact (`docs/consolidation.md`): one stamping rule, one write path, no caller that stamps by itself.
- A background write must never cost the user text they typed or an agent a file it just read.
- Obsidian compatibility is not a constraint for this decision (maintainer, 2026-12-18).
- No new dependency.

## Considered Options

1. **Keep the agent rule** (today). Rejected: not enforced, date only, blind to edits in the app.
2. **Derive it from file mtime.** Rejected: per device, reset by sync.
3. **Derive it from git history at query time.** Rejected: slow, needs the git feature, commit time is not edit time, and a squash rewrites it.
4. **Writer owns two front matter properties.** Chosen.

## Decision Outcome

Chosen option: **4**. Writer writes `created_at` and `updated_at` into the front matter of every note, on by default, and is the only thing that writes them.

### 1. The two properties

- Names are fixed: `created_at` and `updated_at`. They are not configurable.
- The stored form is a UTC instant to the second, written bare so it reads back as a datetime: `updated_at: 2026-12-18T19:42:07Z`.
- **Eligible files** (one predicate, `note_stamp::eligible(rel_path)`): every `.md` file of the vault, chat notes, `project.md` files and agent memory files included (they keep their own older keys beside the two). Not eligible: a file whose name ends in `.excalidraw.md` (tested by suffix, never by file kind), any other extension (`.base` included), and anything under `.agents/`, `.claude/`, `.obsidian/`, `.git/` or `.writer/` other than `.writer/memory/`.
- A note with no front matter gets a block created for it at its next stamp (maintainer's choice). This includes `README.md`, `AGENTS.md` and `CLAUDE.md` at the root of a docs repository opened as a vault.
- **The switch** is one setting in the vault's own Writer config (`.writer/config`, the workspace layer), default on, so every device on the vault behaves the same. It is the first setting stored there by default rather than per device.
- Both keys are recorded as type `datetime` in the property types. A legacy date-only value fits that type and raises no mismatch.

### 2. What counts as an update

One function decides, `note_stamp::stamp(old_text, new_text, now) -> Stamped`, pure and Tauri-free:

- It compares the two texts **with the two keys' lines taken out**. If nothing else differs, the note is not stamped and the two keys keep their old values: a write that only sets `updated_at` (an agent following an old habit) changes nothing.
- If anything else differs (body or any other property), `updated_at` becomes `now`.
- `updated_at` never moves backwards on a device: the new value is `max(now, old + 1 s)`. A stored value more than one day ahead of `now` is treated as a broken clock and replaced by `now`.
- `created_at` is set to `now` when `old_text` is absent (Writer is creating the file) and is never changed afterwards. An existing note that lacks it is **not** given one at an edit: the file's birth time is the clone time on a second device, so only the migration (section 8) fills it.
- A note whose front matter the patcher cannot edit safely (`PatchError::Unparsable`, a key that appears twice, a flow mapping) is written as given and not stamped. A note listed in `git::conflicts::paths` is not stamped until its conflict is resolved. A read-only file is not stamped.

Not an update, by decision: a link rewrite in a note because another note was renamed or moved, the move or rename of the note itself, a git sync or merge writing the file, a restore from history, the agent's Undo, and the migration.

### 3. One write path

`vault_ops` gets the one note-level write, `write_note(root, rel, text, origin)`, with `origin` one of:

- `Edit`: stamps through `note_stamp::stamp`. Callers: the `write_file` command (editor save, with the properties panel's splices and lint's fix on save, Obsidian plugin vault writes, sidebar duplicate), `edit_note` (Bases cells, `property:set`, `property:remove`, `base:create`, chat notes, `project.md`), the CLI text writes (`create`, `append`, `prepend`, tasks, `lint:fix`), `create_file_impl`, and the Python sandbox copy-back.
- `Mechanical`: writes the text as given and records an exemption (section 5). Callers: `relocate` (the staged referrers and the rollback), git (`sync`, `resolve`, `history` restore), the agent's Undo (`changes::restore`), and the migration.

No other code writes an eligible note's bytes. A test lists the direct `std::fs::write` and `write_bytes*` call sites that touch vault `.md` files and fails on a new one.

`property:set`, `property:remove`, a Bases cell and the properties panel refuse to edit the two keys ("Writer keeps this value"). The panel shows them as read-only rows in local time.

### 4. The editor's buffer

Stamping in Rust makes the bytes on disk differ from the text the editor sent, and the reload path would drop text typed meanwhile. So:

- `WriteResult` gains `written: Option<String>`, the text that reached the disk when it differs from the text sent.
- The editor records `written` as its on-disk text (`markSaved`) and applies the two values to its live buffer's front matter with the existing TypeScript patcher, as a change that is not added to undo history and does not mark the buffer dirty.
- If the live buffer's two lines then differ from disk in spelling only, nothing breaks: the next save is compared without those lines, and Rust's stamp is the authority.

### 5. Edits by other programs

Only in a vault where Writer's git feature is live (maintainer's choice: with another sync tool, two devices could stamp the same outside edit differently). Elsewhere only sections 3 and 6 stamp.

- The index keeps, per eligible note, `stamp_hash`: the content hash of the text with the two keys' lines taken out. The index feed is where the old row and the new parse meet (`index/build.rs`).
- A note is a **candidate** when the feed sees, on a live watcher event, that `stamp_hash` changed from a non-null old value and `updated_at` did not change. A first index build, a rebuild, a parser-version re-parse and a scan at startup with no old `stamp_hash` produce no candidate.
- A change at startup that happened while Writer was closed is a candidate like any other (the old row is the last state Writer saw).
- **Exemptions** are content-addressed, not timed, so they work across processes (the app and the `writer` CLI share the index database): a `Mechanical` write inserts `(path, stamp_hash of the text it writes)` into a table of the index database before writing. A candidate whose current `stamp_hash` matches an entry is dropped and the entry deleted. Entries older than one day are removed.
- One stamper per vault root (not per window) holds the candidates. It stamps a candidate when the file has had no event for 5 seconds, no agent turn is running in the vault, and the file's `stamp_hash` and `updated_at` are still the ones observed. It writes through `write_note` with the time set to the file's mtime (never later than now), so an edit made while Writer was closed keeps its own time.
- A note open in an editor with unsaved changes is not stamped in the background; its next save stamps it. An open note without unsaved changes is handed to the editor through the existing open-note path (`open-note-sync`), never through the reload that drops a buffer.
- A file that a sync brings in already carries the other device's newer `updated_at`, so it is never a candidate: devices do not ping-pong.

### 6. Agent turns

- While a turn runs in the vault, the stamper of section 5 waits: a background rewrite between an agent's read and its next edit would break the backend's own file tools.
- At the end of a turn, before `ChangeStore::finish` reads the end images, the runner stamps every eligible note in the turn's change list (the backend's own file tools and shell edits alike) through `write_note(Edit)` against the turn's pre-image. The Changes card, Undo and git's turn commit then all see the stamped text. This runs with or without the git feature.
- Writer's skill text and the agent's instructions say the two keys are Writer's and must not be set.

### 7. Time zones

- Stored values are UTC. Any reader accepts an offset; a legacy value with no zone (a datetime without offset, or a date only) is read as the device's local time, a date as that local day.
- **Display**: the properties panel, pinned chips and Bases cells show local time through one shared formatter.
- **Bases** evaluates in the device's time zone, with the offset **in force at each instant** (today one offset, the one in force now, is applied to every value, which is an hour wrong across a daylight-saving change). `today()`, a `date("2026-12-12")` literal, comparisons, `.date()`, week and day grouping all use the local calendar. The zone comes from the operating system in the app as in the CLI (`local_time::utc_offset_minutes_at`), not from the webview; a missing value is an error, never UTC.
- A local time that does not exist (a daylight-saving gap) is read with the offset before the change; one that exists twice is read as the earlier instant.
- **Output**: a value with a time prints as local time with its offset (`2026-12-18T14:42:07-05:00`) in `format=json`, `csv`, `tsv`, `md` and on the wire; a date-only value stays `YYYY-MM-DD`.
- The index keeps `created_at` and `updated_at` as normalised instants per file (the property when valid, else the file's birth time and mtime). Recents and search ranking read `updated_at` there instead of mtime. `files.mtime` stays the real file time: it drives the unchanged-file skip.

### 8. Sync and migration

- **Merge**: `git/merge.rs` resolves the two keys itself and never offers them as a choice. Both sides parse: the later `updated_at`, the earlier `created_at`. One side parses: that side. Neither parses: this device's. A key only one side has is taken. A value more than one day ahead of this device's clock loses to the other side. This is an exception to "a property changed on both sides to different values is a conflict on that property" (`SPECs/git-sync-spec.md`).
- **Migration** is a CLI command with a dry run by default (it prints what it would write and changes nothing) and an explicit apply. It is run by the vault's owner, never by an agent on its own. It writes through `write_note(Mechanical)`, does not count as an update, and with the git feature lands as one commit.
  - `updated_at`, in this order: the committer time of the note's last content commit when that time falls on the stored date in the device's time zone; else the file's mtime when it falls on the stored date (the file's own time is a valid source for the backfill, maintainer, 2026-12-18); else local midnight of the stored date. "Content commit" skips commits that carry a `Writer-Move` trailer and commits that changed only the two keys. With no stored value: the last content commit, else the file's mtime.
  - `created_at`: a stored date-only value is converted the same way against the file's first commit, then the file's birth time; a missing one is the file's first commit (following Writer's move trailers), else the file's birth time. The dry run says, per note, which source each value came from, so a vault whose file times were reset by a clone shows it before anything is written.
  - History is read in one pass over the commits, not one walk per note.

### Phasing gate

The setting ships off and hidden until three things have landed: the merge rule (section 8), the editor buffer handling (section 4) and the exemptions (section 5). Before that, default-on stamping would turn every concurrent edit into a property conflict and could drop typed text.

### Non-goals

- Configurable property names, or a per-device switch.
- Stamps on `.base` files, drawings, and files under `.agents` and `.claude`.
- A new Bases function such as `file.updated`: the properties are read as properties.
- A history of earlier edit times (git has it).
- Stamping edits made on a device that does not run Writer, other than when a Writer device later sees them (section 5).
- Watcher stamping in a vault synced by another tool.
- Removing the chat notes' and projects' own older created and updated keys.

### Consequences

- Good: every note carries a trustworthy, precise `updated_at` whatever edited it, on every device, without an agent rule. Recents and ranking stop treating a fresh clone as freshly edited.
- Good: Bases date handling becomes correct across daylight-saving changes for every property, not only these two.
- Bad: every edit rewrites one front matter line, so every commit's diff of a note includes it, and a note with no front matter gains a block, `README.md` and `AGENTS.md` included.
- Bad: Bases output for values with a time changes shape (an offset is added). Agents and scripts that parse it see a different string; the `writer-bases` skill is updated.
- Bad: "latest wins" trusts device clocks within a day. A clock that is hours wrong makes a wrong winner for that key (never for content).
- Bad: chat notes and projects carry two sets of timestamps.
- Accepted residual: an outside edit and its stamp are two writes, so git may commit the edit and the stamp separately when the stamp lands after the commit timer. The 5-second quiet period is shorter than the shortest commit delay to make that rare.
- Accepted residual: in a vault without Writer's git, an edit by another program leaves `updated_at` stale until Writer next changes the note.
- Follow-up: the maintainer removes the `updated_at` rule from the vault's `AGENTS.md` after the migration.

## Implementation Plan

Five phases, each landed alone, reviewed and verified before the next. All paths are under `apps/desktop/` unless they start with `SPECs/` or `docs/`.

- **Spec first**: `SPECs/note-timestamps-spec.md`, written in phase 1 from this ADR, linked from `TODOS.md`. Dated amendments, not silent edits, in `SPECs/obsidian-bases-spec.md` (the "timezone-less" line and row U9, the `v_date` definition), `SPECs/git-sync-spec.md` (the property-conflict rule), `SPECs/properties-panel-spec.md` (date rows), `SPECs/document-date-display-spec.md`, `SPECs/search-ranking-spec.md`, `SPECs/new-tab-recent-files-spec.md`.
- **Phase 1, time model, index and display (reads only)**: `src-tauri/src/local_time.rs`; new `src-tauri/src/note_stamp.rs` (eligibility, parsing and normalising a stored value, `stamp_hash`); `index/schema.rs` (two instant columns and `stamp_hash`, `SCHEMA_VERSION` and `PARSER_VERSION` bumped), `index/build.rs`, `index/yaml.rs`, `index/names.rs`, `index/rank.rs`, `index/search.rs`; `src/lib/search-rank.ts` and `shared/search-rank-vectors.json`; `bases/datetime.rs`, `context.rs`, `functions.rs`, `value.rs`, `wire.rs`, `index/bases_source.rs`, `cli/cmd_bases.rs`, `features/bases/rust/commands.rs`, `features/bases/web/lib/cells.ts`; `src/components/editor-area/property-value.tsx` and `pinned-chips.tsx` (read-only local display of the two keys) with one shared formatter in `src/lib/`; `property_types.rs`; the `writer-bases` skill text (`BUNDLE_VERSION`).
- **Phase 2, the merge rule**: `git/merge.rs` (a picker for the two keys in place of `undecided`, with both sides' parsed values), `git/resolve.rs`, `features/git/web/components/merge-page.tsx` (the keys are not offered).
- **Phase 3, Writer's own writes**: `vault_ops.rs` (`write_note`), `note_stamp.rs` (`stamp`), `commands/fs.rs` (`write_file`, `create_file_impl`, `WriteResult.written`), `commands/vault_edit.rs`, `cli/cmd_notes.rs`, `cli/cmd_query.rs` (the refusal), `cli/cmd_bases.rs`, `tasks/ops.rs`, `features/lint/rust/cli.rs`, `pysandbox/writeback.rs`, `src/lib/save.ts`, `src/stores/editor-store.ts`, `src/lib/frontmatter-properties.ts`; the setting in the workspace layer (`shared/settings.schema.json`, `config.rs`), hidden and off; the `writer-cli` skill and the agent's instruction text (`agent/writer_prompt.rs`, the golden).
- **Phase 4, other programs and agent turns, then default on**: the per-vault stamper and the exemption table (`index/`, `watcher.rs`, `commands/index.rs`); `Mechanical` writes in `relocate/mod.rs`, `git/sync.rs`, `git/resolve.rs`, `git/history.rs`, `agent/changes.rs`; the turn-end pass in `agent/runner.rs` before `changes.finish`; the open-note hand-off (`src/lib/open-note-sync.ts`, `src/hooks/use-file-watcher.ts`); the setting made visible and default on; `CHANGELOG.md`.
- **Phase 5, the migration command**: a command in `cli/registry.rs` with its handler, a one-pass history reader in `git/repo.rs` (gix only, ADR 2026-11-24), the commit through `git/message.rs`.
- **Patterns to follow**: byte-minimal front matter edits through `index/patch.rs` (ADR 2026-11-15); every command that touches disk is `async` through `commands::blocking`; registries over per-case branches; logs carry counts and ids, never a path or a note's text.
- **Patterns to avoid**: a caller that stamps by itself; a timed "self-write" window as the exemption; a second definition of eligibility; reading the zone from the webview; filling `created_at` from a file's birth time outside the migration.
- **Tests**:
  - `note_stamp`: a body change and a property change stamp; a change of only the two keys does not and restores them; never backwards; a broken future value is replaced; unparsable front matter, a duplicate key, a conflicted and a read-only note are left alone; a note with no front matter gets a block; eligibility by path, with `.excalidraw.md` and the dot folders.
  - Write paths: each `Edit` caller stamps exactly once; each `Mechanical` caller does not and records its exemption; the inventory of direct writes.
  - Editor: a save returns `written`, the buffer gets the values without becoming dirty and without an undo step, text typed during the save survives.
  - Stamper: an outside edit is stamped once after the quiet period with the file's mtime; a rename's link rewrites, a `writer move` from the CLI process, a sync, a restore and an Undo are not; a first index build and a rebuild stamp nothing; nothing is stamped while a turn runs; a dirty open note is left to its save; two windows on one vault stamp once; a vault without the git feature gets no watcher stamp.
  - Turn end: backend file tools and shell edits are stamped before the end images; Undo still works.
  - Merge: later `updated_at`, earlier `created_at`, one side unparsable, a key on one side only, a far-future value loses; the keys are not in the merge view.
  - Bases: `updated_at >= today()` in a zone west and a zone east of UTC; a summer instant read in winter; a gap and an overlap; output with offset; date-only output unchanged; the shared date fixtures.
  - Migration: the dry run writes nothing; the apply is one commit and stamps nothing as updated; the last-content-commit rule skips move and key-only commits; one history pass.

## Verification

- [ ] Editing a note's body or a property in the app changes `updated_at` to the current UTC second and leaves `created_at` alone.
- [ ] A new note created in the app, by the CLI and by an agent tool has both keys.
- [ ] `writer property:set` on `updated_at` or `created_at` is refused, and a write that changes only those keys leaves them as they were.
- [ ] Renaming a note changes `updated_at` neither in it nor in the notes whose links were rewritten.
- [ ] With the git feature on, a note edited in another editor is stamped once within about 5 seconds of the last change, and a note that arrives by sync is not stamped again.
- [ ] Two devices that edit the same note sync without a conflict on either key and end with the later `updated_at`.
- [ ] An agent turn that edits notes through its own tools and through the shell leaves them stamped, and Undo of that turn still works.
- [ ] Text typed while a save is in flight is still there after the save, and the note is not marked changed by the stamp.
- [ ] In a time zone other than UTC, a Bases filter `updated_at >= today()` matches notes edited since local midnight, and `format=json` prints local time with its offset.
- [ ] The migration's dry run changes no file; its apply produces one commit and no note's `updated_at` becomes the migration's time.
- [ ] Turning the vault's switch off stops all stamping on every device after it syncs.
- [ ] `node scripts/check-adr.cjs --dir docs/decisions` passes.

## More Information

- Decided with the maintainer on 2026-12-18, in two rounds. First: Writer owns both keys, on by default; any body or property change counts; UTC storage with local display and local Bases evaluation; Obsidian is not a constraint; outside edits are stamped after a quiet period; link rewrites and moves are excluded; migration from git history, else the stored date; fixed names. Second, after the code scan: a note with no front matter gets a block; the switch lives in the vault; chat notes, `project.md` and memory files are stamped too; the watcher stamps outside edits only where Writer's git is the sync.
- Decided by the lead from the code scan, for the maintainer's review: the content-addressed exemption table in the index database; the stamp time of an outside edit is the file's mtime; `created_at` is never filled from birth time at an edit; the never-backwards and one-day rules for clocks; the two keys are read-only in the panel, Bases cells and `property:set`; the phasing gate.
- Related: ADR 2026-11-15 (patch front matter lines, the vault index, the Bases engine), 2026-11-16 (the properties panel's text splices), 2026-11-17 (property types), 2026-11-18 (git sync and its Rust merge), 2026-11-24 (gix), 2026-05-08 (the watcher), 2026-12-01 (one rename through `relocate`), 2026-11-23 (turn changes).
- Revisit if: a vault needs different property names; another sync tool has to be supported for outside edits; the one-line churn in commit diffs proves noisy enough to want the value outside the file.
- 2026-12-18, after the review of phase 1 (decided in auto mode, review):
  - **Recency.** Recents and ranking use `updated_at` only in a vault where Writer keeps it (the switch on, from phase 4); everywhere else, and in every vault until then, they use the file's modified time. One predicate where the index computes the column (`note_stamp::index_updated_at`). A vault whose switch is off has no `updated_at` to trust, so this is the lasting rule, not a stopgap. It replaces "recents and ranking use `updated_at`" above.
  - **Chat notes.** The eligible list above excluded everything under `.writer/` except memory, while also saying chat notes are stamped; chats without a project live in `.writer/chats/`. Chat notes are eligible (the maintainer's answer "stamp them too"), through the one rule `code_files::is_chat_note_shape`.
  - **Keys match exactly.** `Updated_At:` is an ordinary property everywhere.
  - **An owned row is read-only only when its value is a date.** An empty or unparsable `updated_at:` stays an ordinary editable, removable row; Writer overwrites it at the next stamp.
  - **`stamp_hash` ignores an empty front matter block**, so the block Writer creates for a note that had none is not an outside edit. Phase 3 must pin that the block it writes hashes the same as the note without it.
  - **A value written with an offset keeps its exact instant** in Bases (printing, numbers, sorting); the earlier-instant rule applies only to a value with no zone.
- Decided by the maintainer on 2026-12-18:
  - **Vault memory files** (`.writer/memory/`) are stamped by Writer's own writes only: when Writer or the agent's memory tool writes one (the phase 3 write path). They are not indexed for stamping and an edit by another program is not stamped later; phase 4 adds nothing for them.
  - **The properties panel** converts a stored value to local time with the webview's time zone (in the app, the OS zone). This is the one exception to "the zone is the OS's, read in Rust"; Bases, the CLI and the index use the zone read in Rust.
  - **Phases 2 to 5 run on their own**: each phase is implemented, reviewed, fixed, verified and squash-merged on its own pull request when clean; small questions are decided with the `writer-decisions` skill and listed in `TODOS.md`. The setting is turned on by default when phases 2, 3 and 4 are in. The migration command is built, never run by an agent.
- 2026-12-18, after the review of phase 2, the merge rule (decided in auto mode, review):
  - **The rule runs only when both sides changed a key.** A change on one side is taken as in any three-way merge: a removal stands when the other side left the key untouched, and a one-sided move backwards is taken (the "never backwards" stamp of phase 3 repairs it at the next write). This narrows "a key only one side has is taken" in section 8.
  - **"Take mine" and "Take theirs" settle the two keys too.** The taken side's text is kept whole, then `created_at` is the earlier and `updated_at` the later of both sides, by the same rule as the merge, so the keys are never a choice anywhere. A tie or an unreadable value keeps the taken side's. A file that is not eligible is taken byte for byte.
  - **Equal instants and two unreadable values keep this device's value.** The result can then depend on which device merges; it is always one side's value and never moves behind both. The sync replays in a line, so this cannot loop.
  - **The path that decides eligibility** is always relative to the vault and is the name the result is written under: this device's path after a rename in the sync replay, the taken side's path in "Take mine" / "Take theirs", the chosen final path on Save. The editor's apply confines its path first (`.git` and paths outside the vault are refused; a note under `.obsidian/` merges, its two keys as ordinary properties).
  - **A taken side whose front matter opens and never closes** is kept byte for byte, and a block added to a text with a byte-order mark goes after the mark.
  - **Where the knowledge lives.** Reading a key's instant (`note_stamp::instant_of`) and the one-day broken-clock bound (`note_stamp::plausible`, `MAX_AHEAD_MS`) belong to `note_stamp`; only the direction (later, earlier) is the merge's. The clock and zone are read once per sync or resolution (`Stamping::system()`) and passed in.
- 2026-12-19, after the review of phase 3, Writer's own writes (decided in auto mode, review):
  - **The switch** is the vault setting `workspace.note-timestamps`, hidden and off until phase 4 makes it visible and on by default. While it is off nothing is stamped and nothing is refused.
  - **Setting or removing either key is refused whatever its value** in `property:set`, `property:remove` and a Bases cell (section 3 has no exception). The earlier note "an owned row is read-only only when its value is a date" is about the panel's display only; the panel's buffer mirrors what the write returned, so an edit of an empty or garbled row that Writer overwrites never shows a value that is not on disk.
  - **A write that only changes the two keys** writes the old text back.
  - **At an edit, `created_at` is exactly the old note's entry**: put back as it was, removed when the old note had none.
  - **A front matter block that opens and never closes** is written as given, as in the merge.
  - **Routed as an edit**: the editor save (properties panel, lint on save and plugin vault writes go through it), note creation, Bases cells, the CLI's `create`, `append`, `prepend`, `base:create`, `lint:fix`, `property:set`, `property:remove`, tasks, chat notes, `project.md` / `AGENTS.md`, the Python sandbox copy-back. **Written as given**: the agent's Undo, the chat relink, the project-move rollback. Relocate and the git writers still write raw bytes; phase 4 routes them with the exemption table.
  - **Memory files**: the memory tool is the agent's own file tools, so today only an editor save stamps one.
  - **`Stamping`** (the clock and zone carrier) lives in `note_stamp`; the write path imports nothing from the git module for it.
  - **Order** (added after the first bot review of the phase 3 pull request): the read of the old note, the stamp and the replacement run under one lock inside the app, so a delayed save never puts an older `updated_at` over a newer one. A separate `writer` CLI process is not ordered by it.
  - **A save writes to the path that was authorised**, never to a path rebuilt from the normalised name; the normalised name only decides eligibility and conflicts.
  - **A task edit that makes Writer add the front matter block** reports the task's new line, and a second step of the same command uses it.
- 2026-12-20, after the second review of phase 3 (review fixes; the stamp-related ones only with the switch on, while the chat-note bound and its refusal run on every save): the old `created_at` entry is restored from its source lines whole (comment and spelling), validated; a nested field of a map-valued owned key is refused against the patcher's resolved target, while a literal top-level `created_at.source` stays ordinary; `base:create` refuses a view whose equality filter names either kept key for an eligible note; the final write text is shaped under the same lock and before the rename, bounding a chat note after its stamp and recording a skill's trust digest from the bytes committed (not the submitted text); the Python copy-back stamps before its per-file check, the vault-wide cap and size account, so a stamped note cannot cross the file limit or vault total and the account sees the stamped size; a chat note whose front matter leaves no room for the truncation marker is refused, never cut; the `base:create` check parses inline `&&` conjuncts and recognizes wrapped property references (`date(created_at)`, `note.created_at.date()`, `file.properties.updated_at`); plugin vault writes return the committed text through `VaultIo.writeText`, `process` and `modify`; the task line remap uses the signed front-matter line difference, so a shrinking entry keeps it.
- 2026-12-21, after the next review pass of phase 3: `base:create`'s equality refusal also walks `or`/`not` filter groups and value-bearing operands (`[...].contains(created_at)`, `date(created_at + "1d")`), keeping `isType`/`isTruthy`/`isEmpty` excluded; a keep-chomped `created_at` restored from its source lines consumes the replacement's trailing blank lines according to its `|+`/`>+` chomping (whitespace-only lines count as blank); a bounded chat note must retain a message header and one that cannot is refused like oversized front matter, while re-saving the same oversized chat that retains unchanged content keeps `updated_at`.
- 2026-12-21, phase 4 as built and after its review (decided in auto mode, review):
  - **Default on comes last.** Phase 4 makes the setting visible and leaves it off; the default is turned on in one change after phase 5, when every phase is in (the maintainer, 2026-12-21). This replaces "phase 4, then default on" in the plan.
  - **Tool folders at any depth.** `.agents`, `.claude`, `.obsidian`, `.git` and `.writer` are not eligible wherever they sit (a project's skills and agent files never get the two keys), except the vault's own `.writer/memory` and `.writer/chats`. This narrows section 1.
  - **`touch_last_used` is bookkeeping**: written as given, so starting a chat does not move a project's `updated_at`.
  - **An open note with unsaved changes** is stamped in the background and the buffer adopts the two values without a reload and without becoming clean or dirty by it (section 5 said such a note is left to its save). A stamp never reloads a buffer, CRLF and byte-order-mark notes included.
  - **A git operation done outside Writer is not an edit.** A candidate whose bytes equal the last commit's for that path is dropped, so a checkout, pull, reset or a pull made while Writer was closed stamps nothing. When the last commit cannot vouch for the bytes (an LFS pointer, `core.autocrlf`), the note is stamped.
  - **One lock for every note write** in a vault that keeps the keys (edits, mechanical writes, relocate's staged commit and rollback, the stamper), and the stamper also holds the repository's write lock and waits while any window of the vault syncs. The candidate is decided inside the index's write transaction, so two windows stamp once.
  - **A file still being written waits**: if its size or modified time moved since it was observed, the quiet period starts again. **Backoff**: a note is not stamped again within 10 minutes of its last background stamp (deferred, not dropped), so a tool that rewrites a note on every change cannot loop with Writer.
  - **The background stamp writes without following a link** and, like the editor's save, replaces the file (new inode: extended attributes such as Finder tags and the creation time are not kept; unchanged from today's saves).
  - **Turn end**: a note changed in a turn with no known earlier text gets only `updated_at`; a binary or oversized earlier image is skipped.
  - **The index reads the property only while outside edits are being stamped** (the switch on and the stamper live); with Writer's git off or paused it reads the file's modified time, so a note edited elsewhere does not sink in recents.
  - **With the Git feature off no note is held back as conflicted**; core does not read a stale conflicts file. The conflicts question reaches core through a static provider slot (the points registry is per app and cannot reach the CLI).
  - **Exemptions** are bounded to a day when consumed and pruned with each index batch; one the database refused is remembered in memory, so a mechanical write never turns into a stamp.
  - **After the first bot review of the phase 4 pull request**: a consumed exemption stays in the table for its day, marked taken (once only for the stamper; a turn end asks whether a note's text is a mechanical write's product, so a `writer move` run by the agent's shell never stamps its rewritten referrers); the lock order is the repository's write lock, the note-write lock, the exemption table's connection, then SQLite's; a change of line endings or of the byte-order mark is another program's edit, never a stamp; the watcher holds saves while it reads an outside change; a turn stamps only the text its ledger holds; with no stamper the app reads `updated_at` from the files, and only the CLI process leaves the stored answer alone. The index schema is 10.
- 2026-12-21, phase 5 as built and after its review, the migration `writer timestamps:migrate`:
  - **`apply` refuses while Writer has the vault open** (confirmed by the maintainer, 2026-12-21: simpler is right here); the dry run works with the app open. It also needs a terminal (so no agent's shell, sandbox or plugin can apply it), a folder that is a vault (`.obsidian`, `.writer`, or a known workspace), and no uncommitted change in a note it would write. Only when Writer's version history is live for the vault, so a version will be saved, it also needs a repository that can save one (no merge or rebase, no conflict, an identity, a signer that answers); a vault with no repository, or with version history off, is migrated without a version. All checked before any note is written. Decided in auto mode apart from the first.
  - **A content commit** is one that changes a note beyond the two keys' lines and beyond retargeted links. This replaces "skips commits that carry a `Writer-Move` trailer" in section 8: those trailers are on every commit that contains a rename, edits included, so a change is skipped only when the one link rewriter proves it is nothing but retargeted links.
  - **A date-only stored value** keeps its day: `updated_at` is the newest content commit on that day, else the file's modified time if it falls on that day, else the start of that local day. A date-only value in the future counts as no value.
  - **A stored exact instant is never rewritten**, even when history disagrees.
  - **A shallow clone** never fills `created_at` from file times for a note created before its boundary; the key is left as it is and counted.
  - **Run it on one device, the one with the full history, then sync.** Values taken from file times differ between devices; the merge rule settles them, but one run is cleaner.
  - **After `apply` every written note's file modified time is the run's** and is not restored (the index's unchanged-file check reads it); with the setting on, recents read `updated_at`.
  - The dry run prints counts by source for each key and warns when many values come from one commit or from file times within one minute. The command is core and saves its one version through a provider slot the git feature answers; `cli/` names no feature.
- 2026-12-21: **the setting is on by default** (the maintainer, 2026-12-21, with phases 1 to 4 on the default branch and the migration in review). A vault with nothing stored keeps the keys; a vault that set it off stays off; opening a vault rewrites no note.
