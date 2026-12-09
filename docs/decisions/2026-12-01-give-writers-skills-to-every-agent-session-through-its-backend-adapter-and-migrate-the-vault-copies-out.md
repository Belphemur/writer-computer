---
status: accepted
date: 2026-12-01
decision-makers: Writer maintainers
---

# Give Writer's skills to every agent session through its backend adapter, and migrate the vault copies out

Spec: [`SPECs/managed-vault-skills-spec.md`](../../SPECs/managed-vault-skills-spec.md) (rewritten by this decision), [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) (the spawn), [`SPECs/opencode-backend-spec.md`](../../SPECs/opencode-backend-spec.md) (the config).

Related:

- [Hand Writer's MCP server to every agent backend through its adapter](2026-11-19-hand-writers-mcp-server-to-every-agent-backend-through-its-adapter.md): the pattern followed here.
- [Follow symlinks that stay inside the vault](2026-11-17-follow-symlinks-that-stay-inside-the-vault.md): its 2026-12-01 note on the skill folders now applies only while the vault install is on.
- [Give agents Writer's own instructions…](2026-12-01-give-agents-writers-own-instructions-and-deny-the-shell-commands-a-writer-tool-replaces.md): skill names in the instructions now come from the adapter.
- [Add OpenCode as an agent backend](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md).

## Context and Problem Statement

Writer's own agent skills come from two places:

- the core skills `writer-cli` and `writer-search`;
- each feature's skills, through `Feature::skills`: `writer-bases`, `writer-excalidraw`, `writer-diagram`, `writer-git`, `writer-lint` and `writer-python`.

Today they reach an agent only by being **copied into the vault** (`managed_skills/`, setting `workspace.managed-agent-skills`, on by default), into `.agents/skills/` and `.claude/skills/`. Each copy carries a marker and a version. That fails in practice:

- The maintainer's vault has both folders as symlinks. The sync skipped them, so `writer-python` never reached Claude. Writer's own chats depended on the state of a folder the user owns.
- It writes Writer files into the vault even when no outside tool needs them. That goes against "write as little as possible, and only in Writer's own places".
- Each new backend would need its own way to find them.

The maintainer (2026-12-01): "Is there a way for us to inject skills directly when running the harness? OpenCode has that, no? Doesn't Claude Code too?", then "be sure it's the way for any new agent too". On the vault copies: "Those are our skills, so we should simply ignore them if they exist; we can have a way to automatically clean up if conflicts", and "like a migration path".

Facts checked:

- **Claude Code 2.1.333** has `--plugin-dir <path>`: "Load a plugin from a directory … for this session only".
  - A probe in a fresh temp folder, with a synthetic plugin `writer` holding a skill `writer-probe`, showed the plugin in the `system/init` event as `writer@inline`. Its skill was listed as `writer:writer-probe`, and the model called it unprompted and answered from it.
  - The organization's enterprise policy blocked claude.ai MCP servers, but not the plugin.
  - The user's own plugins still loaded beside it under `--setting-sources user,project`.
- **OpenCode** takes `skills: string[]` (folder paths) in its config (contract `openapi-2.4.0.json`). Writer already passes the vault's skill folders there (`features/opencode/rust/config.rs`, `discover`).

## Decision Drivers

- Writer's chats always get Writer's skills, whatever the vault's folders look like (symlinks, missing, stale, read-only).
- One source of truth: the bundle is defined once. Each backend only says how it is handed over, as with the MCP server.
- Open for extension: a new backend cannot ship without handing the bundle over, and a test enforces this.
- Write nothing in the vault unless the user asked for it, for outside tools.
- An existing vault migrates by itself. Removal is limited to copies Writer can prove it made (the marker).
- No duplicate skills in a chat.

## Considered Options

- A. **Chosen:** a neutral bundle in the app data folder, plus a `SkillsAdapter` per backend (Claude `--plugin-dir`, OpenCode `skills` paths). Vault copies of Writer's skills are ignored, and a one-time migration removes Writer's marked copies. The vault install becomes off by default.
- B. Keep the vault install as the delivery, now following in-vault links, and accept it. Rejected:
  - Writer's chats would still depend on the vault's folders.
  - It still writes into every vault.
  - Each backend must still discover the vault's folders.
- C. Inject and also keep installing into the vault by default. Rejected: Claude reads the project's `.claude/skills` too, so every Writer skill would show twice (`writer-python` and `writer:writer-python`).
- D. Inject only the skills the vault lacks or has stale. Rejected: injection would depend on the vault's state again, including the symlink cases.
- E. Write the skills into the user's Claude or OpenCode config (`~/.claude/skills`, `~/.config/opencode`). Rejected: Writer never writes another tool's config.

## Decision Outcome

Chosen: **A**.

1. **The bundle.**
   - **Where:** `<app data>/agent-skills/writer/`, Writer's own folder.
   - **What it holds:**
     - `.claude-plugin/plugin.json` (`{"name":"writer","version":"<BUNDLE_VERSION>"}`);
     - `skills/<name>/SKILL.md` and the skills' other files: the core skills plus the skills of every **live** feature (a feature that is off, failed or in safe mode holds its skills, as `held_skills_live` already does);
     - a `writer-bundle.json` stamp: version, fingerprint and feature set.
   - **When it is written:** at startup and whenever a feature switch changes. It is written atomically (a sibling temp folder, then a rename) and only when the stamp differs. It is never written while a session reads it; a session gets the path at spawn.
   - **Rules:** the folder is never a symlink and is never listed or indexed. It is Tauri-free, in `managed_skills/bundle.rs`.
   - The plugin manifest is a format detail of Claude's adapter. Writing it in the one bundle keeps a single folder; the OpenCode adapter ignores it.
2. **`SkillsAdapter`, one per backend** (Tauri-free, beside `ToolsAdapter`, reached from the backend descriptor `agent/backend.rs`):
   - `launch(&Bundle) -> SkillsLaunch` says how the backend is handed the bundle:
     - Claude: argv `--plugin-dir <bundle>` (`claude_stream::build_args`);
     - OpenCode: `<bundle>/skills` appended to the config's `skills` paths (`config.rs`).
   - `skill_name(&str) -> String` says how the backend names a bundled skill: Claude `writer:<name>`, OpenCode `<name>`. Every text that names a Writer skill (instructions, guidance, sub-agent roles) gets the name from here, never as a literal.
   - **Contract:** the backend descriptor requires a skills adapter (no `Option`, no default). A test over every registered backend (`agent.backends`, OpenCode included) checks that its launch carries the bundle path, so any future agent gets the bundle by construction.
3. **Vault copies are ignored in Writer's chats.** A vault or project skill whose name is a bundled skill's name (marked or not) is left out of the pane's skill list and the `/` menu (`agent/skills.rs`, `list_skills`). The bundled entry stands for it. Claude may still load an unmarked copy from the project. The pane does not show it twice, and Settings > Agent lists it as "shadowed by Writer's skill".
4. **Migration, once per vault.**
   - **Trigger:** the first time a vault is opened with this version. The "done" record is kept per vault in Writer's app data (`agent-skills/migrated.json`, keyed by the vault's canonical path), never in the vault.
   - **If the vault install is off** (the new default, or never set), Writer removes, in `.agents/skills/` and `.claude/skills/`, every skill folder whose `SKILL.md` carries Writer's managed marker (any version). It goes through an in-vault link too, following `fs_entry`'s rule. It removes only the files the marker lists, and the folder only when that leaves it empty.
   - **Never touched:** unmarked folders (the user's own skills), adopted skills (marker removed by the user), files the marker does not list, and anything reached through a link out of the vault.
   - **If the user had explicitly set the vault install on,** nothing is removed and the install goes on as before, for outside tools.
   - **Result:** one quiet notice per vault, "Writer's skills now load in every chat; removed N copies from the vault", and the same result in Settings > Agent. A failed removal leaves the record unwritten, so the next open retries; errors are logged as classes, never paths.
   - **Undo:** turning the setting on installs the copies again.
5. **The vault install stays, off by default.** `workspace.managed-agent-skills` defaults to **off**. It is for agents Writer does not start, such as `claude` in a terminal. Settings > Agent: "Install Writer's skills in the vault (for agents run outside Writer)". While it is on, the existing sync runs (marker, versions, in-vault links followed, never removing through a link). Turning it off later runs the same cleanup as the migration. With it on, Writer's chats still use the bundle; point 3 keeps them free of duplicates.
6. **The CLI.** `writer skills:sync` keeps its meaning (the vault install) and refuses with a pointer to the setting when the install is off. New: `writer skills:bundle` prints the bundle path and stamp.

### Consequences

- Good: Writer's chats always have the current skills, with no write to the vault and whatever the vault's folders are.
- Good: a new backend gets Writer's skills by implementing one small adapter, and the contract test makes forgetting it a failing build.
- Good: existing vaults are migrated by themselves, and only copies Writer can prove it made are removed.
- Bad: Claude names the skills `writer:<name>`, while outside tools reading the vault copy see `<name>`. Mitigation: names in Writer's text come from the adapter.
- Bad: an unmarked user copy with a bundled name still loads in Claude beside the bundle. It is shown once and reported as shadowed; renaming it is the user's call.
- Bad: `--plugin-dir` is a CLI flag Writer now depends on. Mitigation: the argv golden pins it, and a missing flag would fail the spawn visibly (Claude rejects unknown flags).
- Neutral: the symlink-follow note of 2026-12-01 still governs the vault install, now an opt-in.

## Implementation Plan

- **Affected paths:**
  - Rust:
    - `src-tauri/src/managed_skills/` (new `bundle.rs`: build, stamp, atomic write; `migrate.rs`: the once-per-vault cleanup over the existing marker logic; `mod.rs`: the vault sync only when the setting is on);
    - `src-tauri/src/agent/backend.rs` (the descriptor gains its `SkillsAdapter`);
    - `src-tauri/src/agent/mcp_wiring.rs` or a sibling `skills_wiring.rs` (the trait);
    - `src-tauri/src/agent/claude_adapter.rs` and `claude_stream.rs` (`--plugin-dir`, `skill_name`);
    - `features/opencode/rust/config.rs` and its adapter (the `skills` path);
    - `src-tauri/src/agent/skills.rs` (shadowing in the list);
    - `src-tauri/src/features/mod.rs` (a switch change rewrites the bundle);
    - `features/python/rust/guidance.rs` and every text that names a Writer skill (names through the adapter);
    - `src-tauri/src/commands/skills.rs` (startup, open, notice);
    - `src-tauri/src/cli/` (`skills:sync` refusal, `skills:bundle`);
  - `shared/settings.schema.json` (default off, label);
  - web:
    - Settings > Agent (the result line, "shadowed by Writer's skill");
    - the pane's notice;
    - the `/` menu;
  - specs: `managed-vault-skills-spec.md`, `native-agent-spec.md`, `opencode-backend-spec.md`;
  - `CLAUDE.md`'s `managed_skills/` line.
- **Patterns to follow:**
  - the MCP server's neutral description plus per-backend adapter (`ToolsAdapter`, `WriterServer`);
  - `fs_entry` for every link check;
  - the existing marker and version logic for what Writer may remove;
  - atomic writes as in `plugins::write_atomic`;
  - the boundary tests (shared code names no backend's format).
- **Patterns to avoid:**
  - writing anything into `~/.claude` or `~/.config/opencode`;
  - hard-coding `writer:` or any skill name in shared code;
  - a backend descriptor with an optional skills adapter;
  - removing an unmarked or adopted skill;
  - logging paths or skill text.

## Verification

- [ ] Claude's argv golden contains `--plugin-dir <bundle>`, and the regenerated goldens differ only there.
- [ ] The OpenCode config test has the bundle's `skills` folder after the vault's folders.
- [ ] Contract test: every registered backend's `launch` carries the bundle path, and a fixture backend without a skills adapter does not compile (or fails the test).
- [ ] Bundle:
  - written once;
  - rewritten on a version change, a fingerprint change or a feature switch;
  - not rewritten when unchanged;
  - a feature that is off has no skill in it;
  - the folder is never a symlink.
- [ ] Shadowing: a vault skill named like a bundled one is listed once, as Writer's, with the shadowed note.
- [ ] Migration, in temp vaults:
  - marked copies of every version are removed in both roots and through an in-vault link;
  - unmarked, adopted and unlisted files are kept;
  - a link out of the vault is left alone;
  - an explicit setting of on means nothing is removed;
  - the record is written only on full success, and the second open is a no-op.
- [ ] Turning the setting off later removes the marked copies; turning it on installs them again.
- [ ] `writer skills:sync` refuses when the install is off, and `writer skills:bundle` prints the stamp.
- [ ] Real temp-dir run (synthetic data, as in the probe): Claude's `system/init` lists `writer:writer-python` from `writer@inline`, and an OpenCode run in the isolated launcher lists `writer-python`.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`, `node scripts/check-adr.cjs --dir docs/decisions`.

## More Information

- The probe script (synthetic plugin, fresh temp folder) is kept in the session scratchpad. A contract test with a fake `claude` replaces it in CI.
- If a future Claude CLI drops `--plugin-dir`, the fallback is `--add-dir` on a folder holding `.claude/skills`. That would be a new ADR.

### Implementation notes, 2026-12-02 (part 1)

- **Where the bundle lives.** The bundle lives in `<app data>/agent-skills/writer-<fp8>/`, with `fp8` being 8 hex characters of the content fingerprint. A pointer file `writer-current.json` names the current folder (`managed_skills/bundle_dir.rs`).
  - **A rewrite** builds a temp sibling, renames it once and replaces the pointer atomically, so a folder a running session holds is never written.
  - **Removal.** Only the startup sweep removes old folders, and it keeps the folder the pointer named on entry (a chat may have just been given it) until the next startup.
  - **Locking.** The startup refresh runs on its own thread under the feature toggle lock, so it never interleaves with a feature switch.
- **Adapter naming.** The adapter trait is `SkillsAdapter` (`launch_bundle`, `skill_name`). `skill_name` is the one place that decides the name a backend invokes a skill by (`writer:<name>` for Claude, the plain name for OpenCode). The web's `/` menu inserts that name as given and never parses namespaces.
- **Query skills.** Each skill's owner declares `BundledSkill.query` (core's `writer-search`, the `bases` feature's `writer-bases`). The project block names only the query skills the bundle holds.
- **OpenCode duplicates.** For two skills of one name, OpenCode keeps the one from the LAST folder in config `skills`, probed with one isolated `opencode serve` 2.4.3 and synthetic data. The bundle is listed last, so it wins over a vault copy.
- **Shadowing.** A vault or global skill with a bundled name is shadowed in the list and the `/` menu (point 3). The bundled row carries `invoke`.

### Implementation notes, 2026-12-02 (part 2)

- **Explicitly on.** The setting's default is off, so a value of on can only come from the user's `config` file. The app and the CLI both read it through `managed_skills::install_on`, from the file, and a job reads it inside the sync lock right before it acts (a window with a stale `Settings` never decides). A user of the old default-on has no key and is migrated; one who had saved `true` keeps the install.
- **One cleanup.** `managed_skills::remove_vault_copies` serves the migration and the setting turned off. It shares `remove_marked_files` with the obsolete-skill pass. Listed folders are grouped by real path, so a linked skills root counts each copy once; a link to a folder it emptied is dropped.
- **A listed file behind a link inside a skill** is kept and does not hold the migration back (it would never succeed); an I/O failure does, and the next open retries.
- **Install on records nothing**, so turning it off later is handled by the setting's own cleanup.

### Implementation notes, 2026-12-02 (review fixes, the lead's decisions)

- **Edited copies are never lost** (the lead's decision). The cleanup deletes a marked file only when it is byte for byte what the current version installs. Any other marked file (edited, or from an older version) goes to the OS Trash; when the Trash fails the file stays and counts as kept, not failed, so the migration does not retry forever. This replaces the sentence of point 4 that removed "the files the marker lists" without condition; the setting's hint says so.
- **Where the setting lives.** It is in Settings > Agent, as point 5 says: its schema category is `Agent` and the Agent page lists its row. The CLI refusal points to Settings > Agent.
- **Checks before any delete.** Every listed path is validated (inside the skill folder, no link, confined) before the first file goes; a refusal keeps the whole folder and is not a failure.
- **The notice is pulled** by the web (`take_skills_notice`), with the window's epoch checked, so it shows exactly once and never for another vault.

### Verification, 2026-12-02

Checked on `writer-computer-agents` at 759ccdbd. The targeted `cargo test --lib` filters ran 93 tests, all passing. The full suites (`cargo test`, clippy, fmt, `vp check`, `vp test run`, `check-adr`) passed when that commit landed.

- **Argv golden: partly.** There is no argv golden file: `shared/agent-golden/` holds event streams only, so "the argv golden pins it" in Consequences is not literally true. Two tests pin the flag instead:
  - `agent/claude_stream.rs::the_skill_bundle_is_the_plugin_directory_of_the_session`: the argv with a bundle is the argv without one plus `--plugin-dir <bundle>`.
  - `agent/runner_tests.rs::a_start_hands_the_bundle_to_the_backend_and_the_block_follows_it`: a fake `claude` records the flag only when there is a bundle.
- **OpenCode order: met.** `features/opencode/rust/config.rs::the_skill_bundle_follows_the_vaults_skill_folders`.
- **Contract: met.** `features/lifecycle_tests.rs::every_registered_backend_hands_over_the_bundle`. `SkillsAdapter` is a supertrait of `RoleAdapter` with no `Option` and no default method, so a backend without one does not compile.
- **Bundle: met.** The `managed_skills/bundle_dir.rs` tests, and `features/lifecycle_tests.rs::the_skill_bundle_follows_what_is_live_and_a_switch_rewrites_it`.
- **Shadowing: met.** `agent/skills.rs::a_bundled_skill_stands_for_the_vault_and_project_copies_of_its_name`, plus the web tests `agent-skills.test.tsx` and `agent-slash.test.tsx`.
- **Migration: met.** The `managed_skills/tests.rs` cleanup and migration tests:
  - every version in both roots is covered, including through an in-vault link;
  - unmarked, adopted and unlisted files are kept, and a link out of the vault is left alone;
  - nothing is removed when the setting is explicitly on;
  - the record is written only on full success, and a failure retries;
  - two migrations started at once run once;
  - a damaged record migrates again;
  - an edited file goes to the Trash.
- **Setting off and on: met.** `a_job_acts_on_the_file_as_it_is_when_it_runs_not_on_what_its_caller_knew`.
- **CLI: met.** `cli/tests.rs::skills_sync_refuses_while_the_vault_install_is_off` and `skills_bundle_prints_the_folder_and_the_stamp_and_writes_nothing`.
- **Real temp-dir run: partly.**
  - **Claude:** a fresh temp folder with `--plugin-dir` on a bundle written by Writer's code. `system/init` listed plugin `writer` from `writer@inline`, with all eight skills as `writer:<name>`. That bundle predates the `writer-<fp8>` layout.
  - **OpenCode:** only the isolated order probe ran, with synthetic folders and a hand-written config.
  - **Still to do:** an OpenCode run on the bundle and config Writer writes, tracked in `TODOS.md`.
- **Not covered by a test, tracked in `TODOS.md`:**
  - the once-per-window, epoch-checked notice;
  - the startup, open and setting-write wiring;
  - a failed or safe-mode feature held out of the bundle;
  - `commands/skills.rs::log_report`, which still logs the vault root on sync problems (the install-on path).

## Addendum (2026-12-08, decided with the maintainer): OpenCode uses MCP skills when Writer's MCP server is wired

**Trigger.** The maintainer: "for opencode if we are able to register our mcp, we don't need to have opencode call our CLI so it shouldn't get injected the skills about our CLI and use the MCP directly like we do for claude code". In a real OpenCode chat, Writer's `writer` MCP server was connected, yet the session still received `writer-cli` and `writer-search`, whose text teaches `writer …` commands in a shell. That is the fallback route, used only when MCP is unavailable (ADR [2026-12-02](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md), point 2).

**Decision.**

1. One bundle on disk, unchanged. Add one declarative bit beside `BundledSkill::query`, owned by each skill's owner: `cli_route: bool`, true only for the two core skills `writer-cli` and `writer-search`, false for every feature skill. No `SKILL.md` changes, so the bundle version and fingerprint do not change. The bit is metadata about _how the skill is delivered_, not another copy of its text.
2. At a chat's start, when Writer can hand OpenCode its MCP server (the same `mcp_wiring::wiring_for_chat` fact that already drives the writer-CLI prompt line: launcher and adapter present, config entry registered and checked in force), give OpenCode a **filtered view** of the bundle: one folder of links to the bundle's individual skill directories, omitting the two `cli_route` skills. That folder is built with the existing immutable link-folder writer of `managed_skills::user_dir`, under the app data folder, and is the last `skills` path of OpenCode's config, as the full bundle is today. When there is no MCP wiring, hand the full bundle's `skills` folder instead, so the CLI skills remain available as the fallback.
3. Claude is unchanged: `--plugin-dir <bundle>` with every skill. A Claude shell fallback still needs both forms in the skills, as ADR 2026-12-02 says. OpenCode has no shell route for these tools, so a connected session has no CLI fallback to preserve; if the server later fails, the plugin tools and the chat's error line remain.
4. The route-driven CLI lines of the prompt and the roles are unchanged. The project block's query-skill sentence follows the skills actually handed over (`query_skills` reads the view), so it no longer names `writer-search` in a connected OpenCode chat; the retained feature skills stay route-neutral. Chat-bound plugin tools (secrets, skills, `run_python`) stay as ADR 2026-12-02 decides.

**Alternatives considered.** A second bundle folder without the CLI skills was rejected: it duplicates the versioning and the content-addressed folder for one delivery difference, and two folders can drift. Adding a name deny to OpenCode's config was rejected: it suppresses the skills through a permission rule rather than not handing them over, and would also apply to a chat of the same server that needs the fallback. Rewriting the skills to say "MCP first" was rejected: it still injects the CLI route the maintainer asked to remove.

**Non-goals.** No SKILL.md edits; no new dependency; no change to Claude, the plugin tools, the user/vault skills, or the feature skills; no per-chat MCP status polling after spawn (the wiring decision is made once, like the bundle itself).

## Implementation Plan

- **Affected paths:** `apps/desktop/src-tauri/src/managed_skills/bundle.rs` (the one `cli_route` field and the two entries), every other `BundledSkill` literal and test fixture, `apps/desktop/src-tauri/src/managed_skills/mod.rs` (one helper that builds the filtered view from `Bundle::skills()` and `Bundle::skills_dir()`), `apps/desktop/src-tauri/src/agent/session.rs` (choose the view after the MCP wiring is computed, before the skills launch), OpenCode config tests and their goldens.
- **Pattern:** one declarative bit in the skill registry, one neutral link-folder helper, no per-backend text. Keep the view last in `config.rs`'s `skills` array and in `server.rs`'s override paths, so it still wins over vault copies of the same name.
- **Avoid:** a second SKILL.md, a hand-written list of CLI commands, a name deny for a bundled skill, or moving the bundle write into the chat spawn.

## Verification

- [ ] A config built for an OpenCode chat with MCP wiring lists the filtered view's `skills` folder and not the full bundle's folder; without wiring it lists the full bundle.
- [ ] The filtered view holds every bundled skill except `writer-cli` and `writer-search`; all other skill names and their files are links to the one bundle.
- [ ] Claude's launch still carries the full bundle; the `SkillsAdapter` contract test still passes.
- [ ] `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`, `vp check`, `vp test run`, `node scripts/check-adr.cjs --dir docs/decisions` pass.
- [ ] Real chat: an OpenCode session reports `writer-cli`/`writer-search` absent from its skills and answers vault queries through Writer's tools; a session started without the launcher keeps the CLI skills.
