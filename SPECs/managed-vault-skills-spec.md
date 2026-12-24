# Writer-managed agent skills in every vault

Status: implemented in code, not run in a real window (see "Not verified"). Parts 1 and 2 of [ADR 2026-12-01](../docs/decisions/2026-12-01-give-writers-skills-to-every-agent-session-through-its-backend-adapter-and-migrate-the-vault-copies-out.md) is in: Writer's own chats get the skills from the session bundle below, not from the vault; the vault install described in the rest of this spec is now an opt-in (off by default) with a one-time migration that takes Writer's old copies out ("Migration" below). Code: `apps/desktop/src-tauri/src/managed_skills/` (logic, Tauri-free), `commands/skills.rs` (app glue), `cli/cmd_skills.rs` (`writer skills:sync`), sources in `apps/desktop/src-tauri/skills/`. Related: [`writer-cli-spec.md`](writer-cli-spec.md), [`search-spec.md`](search-spec.md), [`obsidian-bases-spec.md`](obsidian-bases-spec.md).

## Summary

Writer is an AI-ready editor. Every workspace (vault) always contains Writer-managed agent skills in both `<vault>/.agents/skills/` and `<vault>/.claude/skills/`, so Claude Code and other agents opened in the vault know how to use the `writer` CLI. The editor fully manages them: it installs them when a workspace opens (and at startup for the restored workspace), checks their version, and updates them when the bundled version is newer or the files are missing or altered.

## Goals

- An agent started in any Writer workspace finds accurate, current instructions for `writer` without the user setting anything up.
- One source of truth: the skills are reviewable Markdown in the repository, compiled into the binary; the docs cannot drift from the command registry (tested).
- Safe by construction: confined to the vault, atomic, idempotent, race-safe, never overwrites or deletes a user's own files.

## Non-goals

- No new dependency (`include_str!` and the existing `sha2` through `plugin_store::sha256_hex`).
- No editing of `.gitignore`, `.obsidian` or `.git`. No MCP server or other agent configuration (`CLAUDE.md`, `AGENTS.md`) is written.
- No per-vault setting in the UI yet, no user-authored skill management, no remote updates: a skill changes only with a Writer release.
- No UI notice component yet (none exists); the report is emitted as an event for one to consume.

## The bundled skills (version 1)

| Skill               | Purpose                                                                                                                                                                                                                                                                                                                                                                                 |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `writer-cli`        | Grammar `writer [vault=...] <command> [key=value ...] [flags]`, command groups, output formats, exit codes 0/1/2, vault resolution, commands unavailable in the CLI, safety notes. `references/commands.md` lists every command with its parameters and flags.                                                                                                                          |
| `writer-search`     | `search` / `search:context`: query syntax (`"phrase"`, `-x`, `OR`, `x*`, `tag:`/`path:`/`file:`, `/regex/`), `case`, `limit`, formats, the shell/parser quoting trap, when to use property, tag, link, file or base queries instead, index-busy errors.                                                                                                                                 |
| `writer-bases`      | `bases`, `base:views`, `base:query`, `base:create`; the `.base` YAML (filters, formulas, properties, summaries, views); editing rules (preserve comments, never re-serialize); expression essentials. `references/expressions.md`, `references/recipes.md`.                                                                                                                             |
| `writer-excalidraw` | `excalidraw:create`, `excalidraw:add`, `excalidraw:update`, `excalidraw:read`, `excalidraw:preview`, `excalidraw:export`; the JSON spec (nodes, edges, groups, direction, remove), the draw-preview-fix loop, what to do with the app closed, preview and export needing the app. `references/examples.md`. Contributed by the `excalidraw` feature from `features/excalidraw/skills/`. |
| `writer-charts`     | `chart:create`, `chart:update`, `chart:read`, `chart:data`, `chart:preview`, `chart:export`; when to make a chart, the loop (`check`, `create`, `chart:data`, `preview`, `update`), naming a note's table by `^id`, a base's view, the `.chart` keys, the limits, the embed. Contributed by the `charts` feature from `features/charts/skills/`.                                        |

Each is a `SKILL.md` with `name` (equal to the directory) and a `description` that says what it does and when to use it (80 to 1024 characters, tested). Accuracy rule: every `writer <command> key=` mentioned in a skill must exist in `cli/registry.rs` (see Tests).

Search note: the `the vault index is still being built` message belongs to the app's in-app search commands. The CLI refreshes the index itself and reports `the vault index is busy (...)`; the search skill documents both and says what to do (wait, retry once, do not loop).

## The session bundle (ADR 2026-12-01, part 1)

Every agent session Writer starts is handed the skills from one folder in Writer's own app data, whatever the vault's `.agents/skills` and `.claude/skills` look like (symlinks, missing, stale, read-only). Code: `managed_skills/bundle_dir.rs` (Tauri-free), `features::refresh_skills_bundle` (which features are live), `agent/skills_wiring.rs` (`SkillsAdapter`, below).

```
<app data>/agent-skills/writer-<fp8>/.claude-plugin/plugin.json   {"name":"writer","version":"<BUNDLE_VERSION>"}
<app data>/agent-skills/writer-<fp8>/skills/<name>/SKILL.md ...   the sources as written (no marker)
<app data>/agent-skills/writer-<fp8>/writer-bundle.json           stamp: version, fingerprint, skill names
<app data>/agent-skills/writer-current.json                       {"folder":"writer-<fp8>"}
```

- **Content.** The core skills plus the skills of every **live** feature (`held_skills_live`: a feature that is off, failed or in safe mode holds its skills out). The files are the sources byte for byte; the vault install's marker is not added (the folder is not a vault).
- **A folder never changes once written.** `<fp8>` is the first eight characters of the stamp's fingerprint, a SHA-256 over the `BUNDLE_VERSION` and each skill's name and content hash (`bundle_dir::fingerprint_of`, sorted by name). Different content, a different feature set or a different version is a different folder. The stamp also lists the skill names.
- **When written.** At startup (`features::install`, once every feature has its state, on a spawned thread: never on the setup thread) and after every change of what is live (`features::lifecycle::reconcile`, so a switch and a failure alike). Only when the pointer does not already name the folder for the current content. An app that never names the folder (a test runtime) writes nothing (`features::SkillsBundleHome`, managed by `lib.rs` setup).
- **Atomic, and never under a running session.** The folder is built as a sibling temp folder (no per-file `sync_all`: the rename is the atomicity) and renamed to its own new name, so no folder is ever absent; then `writer-current.json` is replaced atomically (`plugins::write_atomic`). A session is given the folder at spawn (`Bundle::open`, which reads the pointer under the same lock as the writer, so it never sees a half-replaced one) and its path never changes under it. A switch back to a set whose folder is still there only repoints. Older folders and the temp folders of a crashed write are removed at the next startup only (`Sweep::Startup`), never while the app runs; a startup that is slow to write the bundle can sweep a folder a session started in that window holds, which is why that session has no bundle at all in practice (the write precedes the first chat).
- **Never a link.** A symlink at `agent-skills`, at the pointer or at a bundle folder is refused (no write, no follow); the sweep removes only real folders named `writer-<8 hex>` that are not current, never a link; the pointer may only name such a folder, and the folder's stamp must say its own name. The folder is not a vault folder: it is never listed, indexed or watched.
- **Plugin manifest.** `.claude-plugin/plugin.json` is a detail of Claude's adapter and gives the skills their `writer:` prefix, so the folder's name does not matter to Claude. It sits in the one folder so there is a single bundle; the OpenCode adapter points at `skills/` alone and ignores it.
- **MCP view (ADR 2026-12-08).** Each `BundledSkill`'s owner declares `cli_route`: true for `writer-cli` and `writer-search`, the skills that teach the `writer …` shell commands. When a chat's backend has its own tool route and Writer's MCP server is wired for it (OpenCode), the chat is handed `mcp_skills_view`: one immutable folder of links to the bundle's skill folders, without those two, and the project block's query-skill sentence follows the view. Without the wiring, the full bundle is handed over so the CLI skills stay the fallback. Claude always gets the full bundle (its shell fallback needs both forms). The view itself changes no skill text; the retained skills' dangling references to the omitted `writer-cli` were replaced with tool guidance and the bundle version was bumped. The view is written beside the bundle with the user-skills link writer, and the omitted names are refused for that chat when a managed vault copy would otherwise supply them.
- **CLI.** `writer skills:bundle` prints the current folder, `version`, `fingerprint` and `skills` of the stamp (reads only: the app writes the bundle, since only it knows which features are live; with no bundle yet it fails and says to open Writer). It is not an MCP tool.
- **Names.** A backend names a bundled skill through `SkillsAdapter::skill_name` (Claude `writer:<name>`, OpenCode `<name>`); no text for the model spells one, nor the text a feature's guidance gives (`agent/boundary_tests.rs` scans `agent/` and every `guidance.rs`). The project block's "resolve tags and properties with the writer CLI skills (...)" names the skills that declare `BundledSkill::query` (core: `writer-search`; the `bases` feature: `writer-bases`) and that the chat's bundle holds (`managed_skills::query_skills`), and omits the clause when there are none.
- **The pane's list.** `agent/skills.rs::list_skills` lists the bundle's skills first (scope `writer`, the absolute `SKILL.md` path, read with the same bounds as any skill, never through a link out of the bundle). Each carries `invoke`, the chat backend's name for it (`agent_list_skills` takes the chat's backend): the `/` menu inserts and sends it (`/writer:writer-python` for Claude, `/writer-python` for OpenCode), and the backend's own row for it (matched by that exact name) is the same row; another namespace's skill of the same bare name stays its own row. A vault, project or global skill with a bundled skill's name, marked or not, is left out and its path is listed in the bundled entry's `shadows`; Settings says "shadowed by Writer's skill" for each (text: part 2). The web keys its list by project and backend.

Tests: `bundle_dir::tests` (written, a new folder on a skill, feature-set or version change, not rewritten when unchanged in any order, older folders kept while running and swept at startup, `open` never empty while another thread rewrites, a link refused at the parent, the folder, the pointer and the sweep, a pointer that names anything else refused, an unsafe path leaves nothing), `managed_skills::tests` (the bundle is the sources; `query_skills`), `features::lifecycle_tests::the_skill_bundle_follows_what_is_live_and_a_switch_rewrites_it`, `agent::skills::tests` (shadowing, `invoke`, bounds), `cli::tests::skills_bundle_*`, `agent-slash.test.tsx` (the merge, the pick).

## Install layout and markers

For each root in `SKILL_ROOTS = [".agents/skills", ".claude/skills"]` and each bundled skill:

```
<vault>/<root>/<name>/SKILL.md
<vault>/<root>/<name>/references/*.md
```

Installed `SKILL.md` frontmatter is the source frontmatter plus:

```yaml
writer-managed: true
writer-skills-version: 1 # BUNDLE_VERSION of the Writer that wrote it
writer-content-hash: <sha256> # hash of the skill's source files (names + bytes)
writer-files: "references/commands.md" # the non-SKILL.md files Writer wrote
```

and a one-line HTML comment right after the frontmatter (and at the top of each reference file) saying the file is managed by Writer and overwritten on update. To adopt a skill as your own, copy it to another folder name or delete the `writer-managed` line: an unmarked skill is never touched again.

These files are meant to be committed and shared with the vault (they are plain text and identical on every machine with the same Writer version). Writer does not edit `.gitignore`; a user who does not want them tracked adds the two folders themselves or turns the setting off.

## Versioning

- `BUNDLE_VERSION` (`managed_skills/bundle.rs`): a monotonic integer for the whole bundle. Bump it whenever any bundled file changes.
- `BUNDLE_FINGERPRINT`: SHA-256 over every skill's name and content hash. `bundle_fingerprint_is_current` fails when the text changed without updating it, and prints the new value, so a forgotten version bump is a test failure.
- Per-skill content hash: stored in the marker; informational and tamper-evident. Whether files are altered is decided by comparing installed bytes with the rendered bundle bytes (stronger than comparing a stored hash, which a user edit does not update).

## Update policy

Decided per `<root>/<name>` by the installed `SKILL.md`:

| Installed state                                                                                      | Action                                                                                                                                                  |
| ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Directory missing, or only entries Writer would create (interrupted install, temp files)             | **install**                                                                                                                                             |
| Marked, `writer-skills-version` < bundled                                                            | **update** (overwrite changed files; delete files the old marker listed that the bundle dropped)                                                        |
| Marked, same version, any managed file edited, missing or unreadable                                 | **restore** (the files are fully managed; edits are overwritten)                                                                                        |
| Marked, same version, all files identical                                                            | nothing (no write, mtimes unchanged)                                                                                                                    |
| Marked, version > bundled (a newer Writer ran here)                                                  | **leave untouched**, log, report `skipped-newer`                                                                                                        |
| The skill folder, or a folder above it (`.agents/skills`), is a symlink to a target inside the vault | **install / update / restore through the link** like any folder; **never remove** anything through it (obsolete skills, dropped files: skipped, logged) |
| Such a link that is dangling or a cycle                                                              | **skip**, log, report `skipped-symlink` (a problem); a link leaving the vault is an `error`                                                             |
| `SKILL.md` without the marker, or a non-empty folder without `SKILL.md`                              | **never touch**, log a warning, report `skipped-user-owned`                                                                                             |
| Marked skill whose name is no longer bundled (version <= bundled)                                    | **remove** the files Writer wrote, then the folders if empty; user files in them stay                                                                   |
| Unreadable or non-UTF-8 `SKILL.md`                                                                   | treated as user-owned                                                                                                                                   |

Writes of one skill go references first, `SKILL.md` last, so a crash leaves no marker over missing files and the next run reinstalls. Two Writer versions opening the same vault do not fight: the older one leaves the newer one's skills alone.

## Safety

- Every path goes through `vault_ops::confine` (symlinks resolved, `..` and absolute paths rejected, `.obsidian` and `.git` refused). If `.claude` is a symlink out of the vault, that root is reported as an error and nothing is written through it. A symlink that stays inside the vault is followed (decided with the user 2026-12-01; one rule, no "never touch a linked folder" anywhere: installs and updates go through it, removals never do; a common `.claude/skills -> ../.agents/skills` setup works; both roots then coincide and the second pass is a no-op). Classification is `fs_entry::follow_link`, the policy-free half of the one symlink classifier (`resolve_entry` adds the sidebar's visibility rule on top), on every link component of the path: installing never depends on what the tree shows (show-agent-folders, the code-files switch), so `.claude/skills -> ../.agents/skills` works under the notes-only policy; a dangling link, a loop or a cycle is skipped and reported. Below the skill folder no managed file is written or removed through a link (`symlink_in_path` on the unresolved skill folder and the bundled path, checked for every file before the first write, so a refusal leaves the skill untouched), and every removal refuses a path with any link in it. `managed_dirs` and `remove_obsolete` classify entries with `follow_link`, so a per-skill link counts; `list_managed_skill_dirs` returns the listed and the real in-vault paths, deduplicated, so the badge and the editor warning also hit a file opened by its real path.
- Atomic writes: unique temp file in the target directory (`.writer-skill-<pid>-<n>.tmp`), `fsync`, rename.
- Idempotent and race-safe: syncs in one process are serialised by a mutex (several windows can open the same vault); across processes the writes are atomic and deterministic, so concurrent runs converge on identical bytes (test `unlocked_concurrent_writers_leave_complete_files`). A symlink swapped in between the confinement check and the write (TOCTOU) is out of scope, as for the rest of `vault_ops`.
- Deletes only files named by the installed marker (and `SKILL.md`), only inside a marked skill, never recursively.
- Errors are per skill in the report; a failed or read-only root never stops the other root or the app.

## Migration (ADR 2026-12-01, part 2)

The vault install is **off by default**. Writer's chats read the session bundle, so the copies in `.agents/skills` and `.claude/skills` serve only agents Writer does not start. Code: `managed_skills/migrate.rs` (Tauri-free), glue in `commands/skills.rs`.

- **The setting is read where it is acted on.** `managed_skills::install_on(data_dir)` reads the global config file (`config::read_global_bool`, the schema default when the key is absent) and is the one reader for the app glue and the CLI. `run_job` reads it INSIDE `SYNC_LOCK`, right before acting, so the last setting wins and a window holding an older `Settings` never acts on a stale value. On: the sync. Off: the cleanup (`Job::Setting`, every time) or the migration (`Job::Open`, once per vault). Turning it on installs the copies again.
- **One cleanup, `remove_vault_copies`.** It removes every skill folder under the two roots whose `SKILL.md` carries the marker, at any version (a newer Writer's too), through `remove_marked_files`, the same removal the obsolete-skill pass uses with a `Disposal`: a marked file that is byte for byte what the current version installs is deleted; any other (edited, from an older version, of a skill the bundle does not ship) goes to the OS Trash (`trash::delete`, injected in tests) and stays, counted as kept, when the Trash fails. Every listed path is checked (a plain name inside the folder, no link in it, confined) before the first file goes; a refusal leaves the folder whole and counts as kept, never failed. Nothing is removed through a link (ADR 2026-12-02 Addendum (3) point 2): a folder is acted on only by a path with no link in it (`managed_folders` lists a folder through a link too, but the cleanup keeps one reachable only through a link, counted as kept); a dangling link entry to a folder just removed goes itself, and `removed` counts only folders gone whole. Kept, always: unmarked folders, adopted skills (marker removed), files the marker does not list, and anything reached through a link out of the vault. It returns counts (`removed`, `kept`, `failed`), never paths.
- **Once per vault.** The record is `agent-skills/migrated.json` in the app data (`{"vaults": {"<canonical path>": {"removed": N}}}`, `plugins::write_atomic`, never in the vault). One lock holds the check, the removal and the write, so two migrations never both run. It is written only when no folder failed (an I/O error), so a failure retries on the next open; a kept folder does not hold it back. A damaged record just migrates again. When the install is on, nothing is removed and nothing is recorded.
- **Result.** The notice is pulled, not pushed: the job keeps `(epoch, removed)` on the window's state when `removed > 0`, and the web takes it with `take_skills_notice` on mount and whenever the event `skills:migrated` (payload `{removed}` only, no path) nudges it. It is handed out once, and not at all when the window's epoch moved on (a vault switch). The web shows it as the editor notice "Writer's skills now load in every chat; removed N copies from the vault" (`src/lib/managed-skills.ts`, hook `use-skills-migration-notice.ts`). The command `skills_migration` returns the recorded count for the window's vault: Settings > Agent > Skills shows the same sentence as a line, the setting's row, and lists each vault or global skill a bundled one stands for as "shadowed by Writer's skill" (`features/agent/web/agent-skills.tsx`, from `agent_list_skills`' `shadows`).

## Triggers

- `prepare_workspace_state` (`commands/workspace.rs`), shared by the `open_workspace` and `restore_workspace` IPCs and the cold-start restore, calls `commands::skills::spawn_workspace_sync`: a named background thread, after the workspace root is set, non-blocking. `spawn_skills_job` runs `Job::Open`: with the setting on it syncs, with it off it runs the migration above. A sync is about a dozen small reads on a warm vault.
- Result: logged (`log::info` for changes, `log::warn` for conflicts and errors) and, when something changed or needs attention, emitted to the window as the event `skills:sync-report` with `{root, report | error}`. There is no toast component in the app today; showing one is a UI follow-up.
- On demand: the Tauri command `sync_managed_skills({ check? })` (ignores the setting, it is an explicit request) and the CLI command `writer skills:sync [check]`, which refuses with exit 1 and a pointer to the setting (`workspace.managed-agent-skills`, Settings > Agent) while the install is off, as `check` does (prints `<dir>\t<action>[\t<detail>]` per skill, conflicts on stderr, exit 1 on a write error). `check` writes nothing.

## Setting

`workspace.managed-agent-skills`: boolean, global scope (a workspace `.writer/config` cannot override it), default `false`, label "Install Writer's skills in the vault (for agents run outside Writer)", category `Agent` (its row sits in Settings > Agent). While it is on the sync runs; turning it off removes Writer's copies (the cleanup above, edited ones to the Trash), turning it on installs them again. Both the app and the CLI read it with `managed_skills::install_on`. Defined once in `apps/desktop/shared/settings.schema.json`, which also gives `install_on` its default.

## Tests

`managed_skills/tests.rs` (temp-dir vaults, synthetic content only): fresh install in both roots, idempotent second run (bytes and mtimes), upgrade from an older marker with a dropped file, edited/missing file restored, leftover of an interrupted install, unmarked same-name skill and unmarked folder preserved, adopting a skill by removing the marker, newer version untouched, obsolete removal (user files, user skills and newer-Writer skills kept), `check` writes nothing, symlink escape refused (root and skill folder), in-vault symlink followed (install and update through it, nothing removed through it, dropped file below a linked `references` kept, a dangling link inside a followed folder skipped, a mutual loop and a cycle skipped, `.claude/skills -> .agents/skills` coinciding, unmarked same-name skill in a linked target untouched, `check` through a link writes nothing, per-skill links counted as installed with their real path listed, a bundled file that links to a note never written through, the `.claude` link working under the notes-only policy), `.obsidian`/`.git`/`.gitignore`/notes untouched, concurrent runs (locked and unlocked). Bundle checks: table equals the `skills/` directory, valid frontmatter, fingerprint current, every `writer <cmd> key=` in the skills exists in the registry with that parameter, `references/commands.md` lists exactly the registry's commands with exactly their parameters, required marks and flags, every ```yaml example in `writer-bases` parses with the Bases engine. `cli/tests.rs`: `skills:sync`, it refuses while the install is off, and a dangling skills link warns. Migration (same file as the sync tests): marked copies of every version removed in both roots and through an in-vault link, unmarked, adopted, unlisted and out-of-vault kept, a link inside a skill never followed, the install on removes nothing, the record written once and a failure retried, a damaged record, the schema default off.

## Not verified

Not run in a real window or against a real Claude Code session; the exact filesystem-event noise from the writes (watcher, sidebar for hidden folders); Windows rename-over-existing and CRLF checkouts (a CRLF checkout changes the bundled bytes and so the fingerprint test, not the install logic); read-only vault behaviour is covered only by the per-skill error path; whether other agents (beyond Claude Code and tools that read `.agents/skills`) pick the skills up.

## Follow-ups

- Show a notice from `skills:sync-report` (the migration has its own, `skills:migrated`).
- ADR: "Writer manages agent skills inside the user's vault" (decision: bundled in the binary, marker-based ownership, overwrite policy; alternatives: copy once and never update, write to a global `~/.claude/skills`, an MCP server).
