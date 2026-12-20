---
status: accepted
date: 2026-12-02
decision-makers: Writer maintainers
---

# Manage vault and project skills in a Skills feature under Agent

Partly superseded 2026-12-08 by [trust a skill with secrets or home folders from its first approved run until its files change](2026-12-08-trust-a-skill-with-secrets-or-home-folders-from-its-first-approved-run-until-its-files-change.md): the "Always allow" of a skill with secrets, bound to the whole run's hash, and the card on every run of such a skill (addenda 2026-12-02 and 2026-12-03).

Builds on:

- [Give Writer's skills to every agent session through its backend adapter](2026-12-01-give-writers-skills-to-every-agent-session-through-its-backend-adapter-and-migrate-the-vault-copies-out.md): the session bundle and `SkillsAdapter`.
- [Nest a feature under its parent](2026-12-02-nest-a-feature-under-its-parent-feature-with-a-parent-field-in-its-manifest.md): the feature sits under Agent.
- [Give each secret its own consumers](2026-12-02-give-each-secret-its-own-consumers-and-hand-agent-secrets-to-online-python-runs-by-name.md): secrets by name, `ask_user_for_secret`, and the rule that the agent never sees a value.

UX mockup, agreed with the maintainer on 2026-12-02: [`assets/2026-12-02-skills-feature-mockup.html`](assets/2026-12-02-skills-feature-mockup.html). Open it in a browser; it follows the system theme. The steps below refer to it.

![Skills feature mockup, dark](assets/2026-12-02-skills-feature-mockup-dark.png)

Light theme: [`assets/2026-12-02-skills-feature-mockup-light.png`](assets/2026-12-02-skills-feature-mockup-light.png).

## Context and Problem Statement

Today Writer only **lists** skills.

- `agent/skills.rs` reads `<name>/SKILL.md` from `.claude/skills` and `.agents/skills` in the project, the vault and the home folder, and the `/` menu shows them.
- There is no way to create a skill, no switch to stop one being used, and no feature switch.
- Nothing teaches the agent how a good Writer skill is built: a script for the work, secrets by name, questions to the user when unsure.
- A skill reaches Claude only when Claude happens to scan its folder, and reaches OpenCode only through its own config. So the same skill behaves differently per backend.

The maintainer, 2026-12-02:

> "a good way to create new skill for the vault / project and be sure the agent is aware of how to run python, manage secret, create the skill, ask quesiton to the user and have a clear consistent storage for the skill and be sure they are loaded and follow the skills.md spec and are enableable disabalbe in the UI as its own /feature like we have for the python sandboxing"

Then, on the mockup:

- "We need to be sure skills are available to all agents, so we'll manage the symlinks to .claude if needs be or injecting better through plugin".
- "most skill should have a clear coding component for clear determinism and lead the agents towards that".
- "When creating a skill that needs a secret, it should be asked as part of the creation of the skill, either by the agent or by the UI for the user."
- The skills list has no project dropdown: "remove the project dropdown there".

## Decision Drivers

- **One storage place, one format.**
  - Skills live at `<root>/.agents/skills/<name>/SKILL.md`, where `<root>` is the vault or a project folder.
  - The format is the [Agent Skills specification](https://agentskills.io/specification) (`name`, `description`, optional `license`, `compatibility`, `metadata`, `allowed-tools`; optional `scripts/`, `references/`, `assets/`).
- **Every agent gets the same skills,** and the switch works the same for each.
- **Deterministic first.** A skill's work is done by a script; its instructions say when and how to run it.
- **The agent never sees a secret.** Secrets are asked for during creation, by name, through Writer's own surfaces.
- **Write only in Writer's places.** Writer writes no symlinks or other tools' config into the vault. It writes only the skill files the user or the agent creates, and Writer's own `.writer/` file.
- DRY > SOLID > KISS: one validator, used by the form, the agent's tools and the list.

## Considered Options

- **Reach, A (chosen):** Writer hands the switched-on skills to each backend through its session plugin, the same seam as Writer's own bundle (`SkillsAdapter`).
- **Reach, B:** symlink `.agents/skills/<name>` into `.claude/skills`. Rejected: it writes into the vault, Claude would load the skills outside Writer with no switch, and OpenCode still needs its own path.
- **Storage, `.claude/skills`:** rejected. Claude scans it natively, so a switch cannot stop it.
- **Storage, app data:** rejected. It is not synced with the vault and is invisible to agents run outside Writer.
- **On/off in SKILL.md front matter:** rejected. It is not in the spec, and other tools would strip it.

## Decision Outcome

1. **The feature.**
   - `features/skills/` (id `skills`, name "Skills") has `"parent": "agent"`, and its own switch `features.skills.enabled` (default on).
   - Off means: no vault or project skills are handed to any chat, there is no Skills settings page, and the skill tools are not served.
   - Writer's own bundled skills follow the features that contribute them, never this switch.
   - Its own managed skill, `writer-skills`, is contributed through `Feature`, as `writer-python` is.
2. **Storage.**
   - A skill is a folder `<root>/.agents/skills/<name>/` holding `SKILL.md`, plus the spec's optional folders.
   - Its secrets are listed in the front matter, under the spec's free `metadata` map: `writer-secrets: "JIRA_TOKEN JIRA_SITE"` (names separated by spaces).
   - Existing `.claude/skills` and home skills are still read and listed.
3. **On/off.**
   - `.writer/skills.json` holds `{"version":1,"off":["<root-relative skill path>"]}`, written atomically through one write path. It syncs with the vault.
   - A missing file means every valid skill is on. A new skill is on.
   - Home (global) skills keep their switch in the app data dir, per device (`skills/global-off.json`), because they are not in the vault.
   - SKILL.md is never edited for a switch.
4. **Reach: every backend, through the session plugin.**
   - At session start, Writer builds, in the app data dir, the list of switched-on skills for that chat: its project, the vault, global, never shadowing a bundled name.
   - Claude gets them through a second `--plugin-dir`: a folder of symlinks `skills/<name>` pointing to each skill folder, written atomically. Writer writes no file in the vault for this.
   - OpenCode gets the folders as `skills` paths in its config.
   - This is a new `SkillsAdapter` method beside `launch_bundle`.
   - A skill in `.claude/skills` is still loaded by Claude natively, whatever the switch says. Its row says so and offers **Move to .agents** (a `relocate`-style move of the folder).
   - A chat keeps the skills it started with. Changes apply to the next chat.
5. **One validator** (`skills_spec.rs`, Tauri-free) implements the spec:
   - the name is 1–64 characters, `[a-z0-9]` and single hyphens, no leading or trailing hyphen, and equal to the folder name;
   - the description is 1–1024 characters;
   - `compatibility` is at most 500 characters;
   - `metadata` maps strings to strings;
   - the size caps already in `agent/skills.rs` still apply.

   Its findings are typed. An error means the skill is not loaded. A hint means it still loads: "Instructions only: a script would make it repeatable". The form, the agent's tools, the list and the loader all use it.

6. **Settings > Agent > Skills** (the mockup's step 1):
   - scope tabs All / Vault / Global, plus search;
   - groups by place, one group per project, with no project filter;
   - per skill: name, description, badges (scripts, secrets, `.claude`), the switch, and a ⋯ menu (Open SKILL.md, Reveal, Move to .agents, Delete to trash);
   - errors in the danger colour, hints in grey;
   - Writer's skills listed read-only, as "Follows its feature".
7. **New skill form** (the mockup's step 2):
   - Name and Description, checked live by the validator.
   - Where: the vault, or one project folder.
   - Instructions.
   - Folders, with `scripts/` on by default: a `scripts/run.py` starter, run through `run_python` / `run_python_online`.
   - "Secrets the script needs": for each name, either "Already stored · granted to Agent" or a password field.
   - Create writes the files, stores the filled secrets through the one Keychain write path, granting them to Agent, turns the skill on and opens SKILL.md in a tab.
   - An "Ask the agent to write it" button starts a chat with the form's content as the request.
8. **The agent's tools** on Writer's MCP server, served while Skills is live:
   - `skill_list`: names, places, on/off and findings.
   - `skill_create` / `skill_update`: place, name, description, body, files under `scripts/`, `references/` and `assets/`, and `secrets` (names).
   - Each write first runs the validator; a finding is returned to the agent and nothing is written.
   - Each write **shows a card** in every permission mode, including auto, except the automatic mode of point 10: a skill is instructions every later chat follows. The card shows the place, the files and their full text, and the secrets.
   - A secret not yet stored has its password field **in the same card**, with the agent's hint labelled as written by the agent, and the sentence "The agent never sees these values. Only Writer stores them, in your system keychain."
   - Create writes the skill and stores the secrets. The tool result names the secrets, never a value.
   - The agent cannot delete a skill or switch one off; only the user can, in Settings.
9. **The `writer-skills` skill** teaches the agent:
   - the spec and Writer's storage;
   - to put the work in a script with a dry run where it changes things, and keep the instructions to when and how to run it;
   - to declare secrets by name, never in a file;
   - to ask the user, with the question tool, when the target or a choice is unclear;
   - to test the script with `run_python` before creating the skill.

   `writer-python` keeps the details of running Python and secrets, and links to `writer-skills`.

10. **The agent proposes skills on its own (system prompt).**
    - Like Hermes Agent's skills, the agent is told to turn complex or repetitive work into a skill.
    - The maintainer, 2026-12-02: "clearly say as part of system prompt that creating skill is the way to go when work is complex or is repetitive and that a skill will be usueful to track more about this and suggest the user to create one or even create one automatically and tell the user about it, like how Hermes does that".
    - The Skills feature contributes one guidance line to Writer's system prompt for every backend, through the same contribution the Python sandbox uses (`features/python/rust/guidance.rs`). It is present only while Skills is live. It says:
      - When a task is complex, has several steps, or the user has asked for it before, it belongs in a skill: a script for the work, and short instructions for when and how to run it.
      - A skill also keeps what was learned (the commands, the edge cases, the user's choices), so the next chat starts from it.
      - Before ending such a task, check `skill_list`. Then, depending on the setting below, offer the skill or create it, and always tell the user its name and where it lives.
      - Prefer updating an existing skill to creating a near-duplicate.
    - **Setting** `agent.skills.auto-create`, under Settings > Agent > Skills:
      - **Suggest** (default): the agent offers it in one line ("This would make a good skill, `jira-sprint`. Create it?"). Its `skill_create` shows the card of point 8.
      - **Automatically**: the agent creates or updates the skill without asking first. The chat then shows a "Skill created" card naming the skill and its place, with **Open**, **Switch off** and **Delete**.
    - The front matter of an agent-made skill gets `metadata: writer-created-by: agent`, and the Settings list marks it.
    - Two exceptions, in both modes:
      - A skill that needs a secret not yet stored always shows the point 8 card, with its secret fields, because only the user can enter a value.
      - An update to a skill the user wrote always shows the card.
    - Decided by the lead from the maintainer's words (2026-12-02). Default **Suggest**: an automatic write is instructions every later chat follows. Review.
11. **The `/` menu** shows each skill with its place as a badge (Project, Vault, Global, Writer). A skill that is off or invalid is not listed.

### Consequences

- Good: one place and one format for skills, the same skills for Claude and OpenCode, and a real switch.
- Good: skills lean on scripts, so their results repeat, and secrets never pass through the agent.
- Good: the card on every agent write keeps a model from quietly planting instructions for later chats.
- Bad: `.claude/skills` skills cannot be switched off for Claude. Mitigation: the row says so and offers the move.
- Bad: a second plugin folder per session in the app data dir. It is small (symlinks), and is rebuilt only when its list changes.
- Neutral: `writer-secrets` lives in the spec's free `metadata` map, so other tools keep it unchanged and ignore it.

## Implementation Plan

- **Order:** after the parent nesting and the secrets work land; the creation card needs the secrets write path.
- **Affected paths:**
  - `apps/desktop/features/skills/` (manifest with `parent`, settings fragment, `rust/` commands, CLI and MCP tools, `skills/writer-skills/SKILL.md`, `web/` Settings page, form and card);
  - `src-tauri/src/agent/skills.rs` (scan `.agents/skills` as the primary place, apply the switch, findings);
  - a new Tauri-free `skills_spec.rs` (the validator) and `skills_state.rs` (`.writer/skills.json`, global switch file);
  - `agent/skills_wiring.rs` (`SkillsAdapter` gains the user-skills launch) with `claude_adapter.rs` and `features/opencode/`;
  - `managed_skills/bundle_dir.rs` (the per-session user-skills folder, atomic);
  - `features/agent/web/components/` (skill create card, `/` menu badges);
  - `plugin_secrets.rs` (used, not changed);
  - `SPECs/agent-skills-spec.md` (new);
  - `AGENTS.md`; bump `BUNDLE_VERSION`.
- **Patterns to follow:**
  - the `Feature` trait and nesting;
  - the bundle's atomic folder writes;
  - `fs_entry` and confinement for every path;
  - `relocate` for moves;
  - the existing permission card;
  - the secrets write path;
  - `docs/design.md` terse UI.
- **Patterns to avoid:**
  - writing `.claude/` or `.obsidian/`;
  - symlinks or config in the vault;
  - a second validator in TypeScript (the web calls the Rust one);
  - any secret value in a tool result, file, log or event;
  - `if backend == "claude"` outside the adapters.

## Verification

- [ ] The validator matches the spec: name rules, the name equals the folder, description and compatibility lengths, metadata types. It is pinned by vectors shared with the web form's display.
- [ ] A valid skill in `.agents/skills` of the vault or a project reaches both Claude (plugin dir) and OpenCode (skills path) through fakes. Switched off, it reaches neither. Invalid, it reaches neither and shows its finding.
- [ ] `.writer/skills.json` is the only file written for a switch; global switches go to the app data dir; SKILL.md is unchanged.
- [ ] `skill_create` always shows a card, auto mode included; a finding writes nothing; the agent cannot delete or switch off.
- [ ] Secrets typed in the form or the card reach the Keychain document and nothing else (sentinel test); the tool result names them only.
- [ ] The system prompt has the skills line only while Skills is live, for Claude and OpenCode. In Suggest mode `skill_create` shows the card. In Automatically mode it writes, then shows the "Skill created" card with Open, Switch off and Delete. A missing secret, or a skill the user wrote, always shows the card.
- [ ] Skills feature off: no user skills in any chat, no Settings page, no skill tools; Writer's bundled skills unchanged. Agent off hides and stops Skills.
- [ ] No file is written under `.claude/` or `.obsidian/`, and no symlink is created in the vault.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.

## Addendum, 2026-12-02: Writer runs a skill's scripts; shell runs are caught and redirected

The maintainer, 2026-12-02: "security matters, catching skill call and redirecting them is a way to do it for writer to be sure its actually running the python etc ... with the right way to have secrets". Decided in auto mode by the lead; for the maintainer to review.

1. **`skill_run`.** A new MCP tool served while Skills is live, for every backend. Its arguments:
   - `skill`, the name;
   - `script`, a path under that skill's `scripts/`;
   - `args`, a list of strings;
   - optional `files`, the same as `run_python`'s.

   Writer resolves the script inside the skill folder, with confinement and no symlink out. It then runs the script **in the app** through the same path as an online Python run with secrets (secrets ADR, Addendum (2)):
   - the secrets are the skill's own `metadata.writer-secrets`, never ones the agent names;
   - the values are read from the keyring in the app;
   - the output is scrubbed.

   A skill whose scripts don't use the network runs offline, through `run_python`'s rules. A skill declares that it needs the network with `metadata.writer-network: "online"`, shown on its card and in Settings.

2. **Its approval** is a Writer card, in every permission mode. It shows the skill, the script's full text, the arguments, the files and the secrets.
   - **Always allow** is per skill, per project, bound to a hash of the skill folder's contents (SKILL.md and `scripts/`). Editing the skill makes it ask again.
   - The approval lives in the keyring document with the other approvals.
3. **Catching shell runs.** A shell call that runs a file in a skill folder is refused before it runs, on every backend and in every mode. That covers any skill folder Writer lists: `.agents/skills/*/`, `.claude/skills/*/`, the home ones and Writer's bundle. "Runs" means an interpreter, or the file executed directly; the same check covers a `cd` into the folder followed by a relative run.
   - The refusal tells the agent to call `skill_run` with that skill and script.
   - How the shell is caught, for both backends and in every mode, is [Gate every agent shell call through one Writer decision](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md): a `PreToolUse` hook over Claude's stdio control channel, and OpenCode's shell always asking Writer.
   - The check is pure Rust, shared by both backends, and its cases are pinned by test vectors.
4. **Only Python runs in the sandbox.** A script that is not Python gets the finding "Writer runs Python skill scripts only; this one cannot run". It is refused both by `skill_run` and by the shell catch. The New skill form and the `writer-skills` skill create Python scripts only.
5. **The guidance line and `writer-skills`** tell the agent to run skill scripts with `skill_run` only, and that the shell refuses them.

Verification, in addition to the list above:

- [ ] `skill_run` runs the skill's Python script in the app, with that skill's declared secrets only, and returns scrubbed output. A value never appears in a result (sentinel test).
- [ ] The card shows the script text and arguments. Always allow stops asking for that skill and project until a file of the skill changes.
- [ ] Shell calls are refused with the redirect, with test vectors for `python3 .agents/skills/x/scripts/run.py`, `cd .agents/skills/x && ./scripts/run.py`, `uv run …/scripts/run.py` and a `.claude/skills` script. This holds in auto mode for Claude (hook) and OpenCode.
- [ ] No hook config is written to a file in the vault or in `~/.claude`.

## Addendum, 2026-12-02 (2): Fix skills, duplicates and the `.claude` row

The maintainer, 2026-12-02, with a screenshot of the Skills page: "since we can see the skill that aren't following convention and needs to be fixed, we should have a button at the top, fix skill that aren't following proper structuture next to new skill so the agent could take care of fixing what's wrong". The screenshot also showed every skill twice (`.claude/skills` and `.agents/skills`) and greyed half-on switches on the `.claude` rows. The lead decided the details in auto mode; the maintainer can review them.

1. **A Fix skills button** sits beside New skill, shown only when a skill Writer can write has an error or a hint. Its label carries the count ("Fix 3 skills").
   - It opens a new agent chat at the vault root, with a first message Writer writes. The message lists each skill (place and name) with its findings, quoting the validator's messages, and asks the agent to fix them with `skill_update` following `writer-skills`. Errors come first, then hints: a script for an instructions-only skill.
   - Every write still shows the review card.
   - Skills Writer cannot write are listed in the message as "move to .agents first": the `.claude` ones and the global ones.
   - The row's own "Ask the agent to add one" link becomes the same flow for that one skill.
2. **One row per skill, even when it is in two folders.**
   - If `.agents/skills/<name>` and `.claude/skills/<name>` are the same folder (one links to the other, or the whole `skills` folder is a link), the row shows once with a "linked in .claude" note. **Move to .agents** is not offered, since moving one would break the other.
   - If they are two copies, one row shows the `.agents` copy and notes "also in .claude: same" or "also in .claude: differs". It offers **Remove the .claude copy**, to the trash, with a confirmation that says so when the copies differ.
   - The check uses the canonical path and `fs_entry`. Writer never follows a link out of the vault.
3. **The `.claude` row has no fake switch.** Where Claude loads the skill itself, the switch is replaced by a "Loaded by Claude" label, and the row keeps Move to .agents. A disabled switch that looks half on is not used.

Verification:

- [ ] Fix skills appears only with findings, opens a chat whose first message lists exactly the writable skills with their findings, and each fix goes through the card.
- [ ] A linked pair shows one row with no move. A copied pair shows one row with the same/differs note and Remove the .claude copy (to the trash).
- [ ] `.claude` rows show "Loaded by Claude" and no switch.

## Addendum, 2026-12-02 (3): Writer owns how `.claude/skills` reaches Claude

The maintainer, 2026-12-02: "How do we deal with .claude being a symlink to .agents ? we should surely take full ownership of this and clean things up", then, after a gap analysis covering both backends: "yes addendum and implement. No need to pin opencode though". The lead decided in auto mode; the maintainer can review.

A common setup links `.claude/skills` to `.agents/skills` (or links each skill), so that Claude Code in a terminal sees the `.agents` skills. In a Writer chat, Claude then loads each skill twice: natively as `<name>`, and from Writer as `skills:<name>`. Writer's switch controls only the second.

1. **In Writer's Claude chats, Writer is the only source of vault, project and home skills.** At launch, Writer adds `Skill(<name>)` to `--disallowedTools` for every skill Claude would load natively from a project or user `.claude/skills` that Writer hands itself or that is switched off or invalid.
   - That ends the double load, and every switch holds, `.claude` rows included.
   - The rows' "Loaded by Claude" label is replaced by the ordinary switch.
   - Writer's bundle (`writer:`) and the user-skills plugin (`skills:`) are never denied.
   - **Probe first:** run the real `claude` in a fresh temp HOME with synthetic skills. It must show that a `Skill(<name>)` deny stops a native project skill and a native user skill, and that a plugin skill with the same base name is unaffected. If it fails, keep the "Loaded by Claude" label and record why. Don't drop the `project` settings source.
   - **Probe result, 2026-12-02: it failed, so the denies are not built.** A real `claude` 2.1.333 in a fresh HOME, against a local fake Messages API that asks for one `Skill` call per run (synthetic skills, no login, no network; `src-tauri/src/agent/fixtures/claude-skill-deny-probe.json`, pinned by a test in `claude_adapter.rs`):
     - `Skill(<name>)` stops the native project skill and the native user skill, as hoped.
     - It also stops the plugin skill `skills:<name>` of the same base name. A qualified `Skill(skills:<name>)` stops only the plugin one. So no deny can stop the native copy and keep the handed one, which is the case it was for.
     - The `init` skill list does not show a deny, so only a real call can tell.
     - No deny can stop the native copy and keep the handed one, so the original plan (a deny for every native skill Writer hands) is not built. D1 below is what replaces it.
     - The `project` settings source is kept.
2. **The cleanup code never works through a link.** Every removal or move under `.claude/` and `.agents/` refuses to act through a link: `managed_skills/migrate.rs` (removing Writer's old marked copies), the skill store, and the sync. A test covers a `.claude/skills` link to `.agents/skills` with a marked Writer copy inside it: nothing in `.agents/skills` is touched.
3. **Outside Writer, the user can opt in to Claude respecting the switches.** The setting is `workspace.claude-skills-folder`, labelled "Make vault skills available to Claude Code outside Writer", off by default, in Settings > Agent > Skills. When it's on:
   - Writer owns `<vault or project>/.claude/skills` as a folder of per-skill links, one for each switched-on, valid `.agents` skill. It's marked by `.claude/skills/.writer-managed`, and Writer rebuilds it on every switch change, create, delete or move.
   - An existing whole-folder link from `.claude/skills` to `.agents/skills` is replaced by the managed folder, after one confirmation. The link goes; no file is lost.
   - Writer never removes or changes a real file or folder there that it didn't create. A copy keeps "Move to .agents" and "Remove the .claude copy".
   - The managed links are added to Writer's managed `.gitignore` block, so devices that can't follow links don't sync them.
   - Turned off, Writer removes only what its marker says it created.
   - This is the one exception to "never write in another tool's folders". It is opt-in, under a marker, and limited to links Writer can rebuild.
4. **OpenCode needs no change for Writer's chats.**
   - The vault's folders are not loaded natively (project config off).
   - Home skills that are switched off or invalid are denied (`permission.skill`).
   - A skill seen twice is one skill there, because OpenCode identifies skills by bare name.
   - OpenCode run in a terminal reads `.agents/skills` itself, and Writer does not write OpenCode's config, so there every valid skill loads.
5. **The page says where switches apply,** in one line under the scope tabs: "Switches apply to agents Writer starts; with Claude Code outside Writer on, also to Claude Code in a terminal."

Verification:

- [ ] Probe: `Skill(<name>)` stops native project and user skills, and plugin skills are unaffected. The fixture is scrubbed.
- [ ] In a Writer Claude chat with `.claude/skills` linked to `.agents/skills`, each skill loads once (as `skills:<name>`) and a switched-off one not at all. Tested with a fake CLI checking the argv denies.
- [ ] `migrate.rs`, the store and the sync never remove or move through a link (the linked-folder test).
- [ ] With the setting on, `.claude/skills` holds links to exactly the switched-on valid skills and follows changes. An existing whole-folder link is replaced after confirmation, real files are never touched, the links are git-ignored, and turning the setting off removes only marked items.
- [ ] The scope line shows on the page.

### Decided in auto mode, review (2026-12-02)

Review notes on Addendum (3), by the lead after the first review. Each is decided in auto mode and marked for the maintainer to review.

- **D1 (replaces the denies of point 1): hand nothing Claude already loads, refuse only the off.** Decided in auto mode, review.
  - With the plugin dir, Writer does not hand `skills:<name>` for a skill that Claude already loads natively from the vault's or the project's `.claude/skills`, whether that is Writer's managed link (point 3), a link the user made, or a twin.
  - Writer adds `Skill(<name>)` to `--disallowedTools` only for a native skill that is switched off or invalid, in any place (project, vault, home), and hands no skill of that name. The probe showed a deny blocks every copy of the name, which is what an off skill needs. A bundled name is never refused, since that would stop the bundle's skill.
  - Each skill then loads once and every switch holds, `.claude` rows included: they get the ordinary switch, and the "Loaded by Claude" label (and its "cannot stop it" line) goes.
  - It is the Claude adapter's call (`SkillsAdapter::refusals`, `agent/skills.rs::native_refusals`), from the inventory and the switch state; OpenCode keeps refusing only its global skills. A `.claude` skill's switch is `.writer/skills.json` under its own folder, like any other. OpenCode still loads `.claude/skills` natively; D4 below closes that gap.
  - Pinned by `tests/agent_fake_claude.rs`, which starts the fake CLI with the real argv and reads it back, and by unit tests of `native_refusals`.
- **D2: Writer's own marked copy is still removed by its own path.** Decided in auto mode, review. Point 2's "nothing in `.agents/skills` is touched" means never _through a link_: a Writer-marked copy at a direct `.agents/skills/<name>` is removed by that path, also when `.claude/skills` links to the folder. The user's own skills and anything reached only through a link stay. The verification line reads: "with `.claude/skills` linked to `.agents/skills` and a marked copy inside, only that copy is removed, by its `.agents` path; nothing is removed through the link".
- **D3: a delete the user asked for still trashes the folder behind a link.** Decided in auto mode, review. The Skills page's confined, confirmed trash of the canonical folder (skills-fix) is an exception to point 2, because the user asked for that delete. A move (`move_to_agents`) still refuses a link above the skill, through `refuse_linked_parent`.
- **Links in git (point 3).** The links and the marker are lines of Git's managed `.gitignore` block, asked of Skills through the provider point `git.ignore-lines` (`git/api.rs`). Skills never writes `.gitignore`; Git writes the lines on its own pass, only for a vault it has set up and not stopped, under its repository lock, and keeps none when nobody answers. Decided in auto mode, review.
- **D4: OpenCode denies off or invalid native skills through `permission.skill`.** Decided in auto mode, review. The rule vault and global skills already use: `name_keyed_refusals` (the OpenCode adapter) adds the names of native `.claude` skills that are off or invalid, minus any name a handed or bundled skill carries. OpenCode hands everything and keeps one skill per bare name, so nothing is left unhanded there.
- **One switch per pair.** A native `.claude/skills/<name>` whose same-place twin of `.agents/skills` exists takes the twin's switch (`inherit_twin_switch`, through `claude_twin_dir`, in the scan): the page writes the `.agents` key only. A pair switched off is refused at launch as `Skill(<name>)` whether the twin is a link or a copy.
- **A handed skill held back says so.** When a native copy that is off or invalid refuses a name, the row of the skill of Writer's storage with that name reads "Not loaded: the .claude copy is off" (or "invalid"), from the same `Refusals` a launch uses (`DiskSkill.held_back`). A name the refusal cannot spell (`valid_name`) gets no deny, is not handed and its row says so.
- **Git's ignore lines are asked in three ways.** `git.ignore-lines` answers `NotYet` (the contributor has not refreshed that vault: git keeps the lines it has and asks again on its next pass), `Lines { lines, generation }` (written when the generation is not the one last written), and no contributor (the lines go). Git applies `is_literal_line` to what it is given, since it owns the file.

## Addendum (2026-12-03, decided with the maintainer): skills written for outside Writer

Many existing skills were written to run outside Writer. They use a shell `uv run`, a secret read from a file in the home folder, and packages installed with `uv run --with`. In Writer each of these fails differently, and the agent falls back to inline `run_python` with a card on every call. The maintainer chose all three layers (the first is in the shell gate ADR's addendum of the same day):

- **`skill_run` installs the script's own dependencies.** It reads the script's PEP 723 header (`# /// script` with `dependencies = [...]`) and installs them through the sandbox's environment cache, exactly as `run_python`'s `dependencies` does. The header is part of the script, so it is in the skill's hash: a changed header asks again. Today's `dependencies: String::new()` in `features/skills/rust/ipc.rs` goes away.
- **The checker flags "written for outside Writer"** (`skills_spec.rs`, hints, never errors: the skill still loads). It flags:
  - a script that reads a file under `$HOME` or `~` that looks like a credential (`*.key`, `*token*`, `.netrc`, `~/.config/*/credentials`);
  - a script that imports a module that is neither in the standard library nor in its PEP 723 header;
  - a script that opens network connections while the skill has no `writer-network: online`;
  - a body that tells the agent to run the script with `uv run`, `python` or a shell function, rather than `skill_run`.

  Each hint says what to change. The detection is heuristic and lives in one place, with shared vectors.

- **"Migrate N skills"**, beside "Fix N skills" in Settings > Agent > Skills, counts the writable skills that have those hints. It opens a chat that asks the agent to update each one with `skill_update` (one review card per skill). The changes follow the recipe in the bundled `writer-skills` skill:
  1. declare each secret by name in `metadata.writer-secrets`. The user enters the value in Writer's entry window, never in the chat;
  2. read it from the environment variable of that name, falling back to the old file only when the variable is unset, so the skill still works outside Writer;
  3. add `writer-network: online` when it uses the network;
  4. add the PEP 723 header for its packages;
  5. rewrite the body's run instructions to `skill_run` (`writer skill_run …` when the tools are missing), keeping the outside-Writer form in a short "Outside Writer" note.

  The recipe never moves a secret's value. It never reads the old file itself, and never asks the user to paste it.

## Addendum, 2026-12-03: the limits stay at 64 KiB; an update is judged on its result (decided with the maintainer)

A user's `skill_update` was refused on every call because its `SKILL.md` was 66 KB, over the 64 KiB cap, even for a call that would have shrunk it. Raising the limit to 1 MiB was considered and dropped: "keep 64kb as before, it makes sense."

- **The limits stay**: `SKILL.md` and the socket message at 64 KiB, a file of a skill at 256 KB.
- **An update is judged on its result.** The current `SKILL.md` is read up to 1 MiB, only to plan the update, so a call that replaces an oversized `SKILL.md` with one that fits is accepted. A call that leaves it oversized (it only adds files, say) is refused with "SKILL.md is over 64 KB: shorten it in this update (move detail into references/)". A current `SKILL.md` over 1 MiB can only be replaced (the call must carry `body`).

## Addendum (2026-12-03, decided with the maintainer): `run_python` recognises a skill's script and hands it to `skill_run`

**Trigger.** The agent sometimes runs a skill's script through `run_python`. It pastes the script's text, or it loads the file from the skill folder (`exec(open(".agents/skills/x/scripts/run.py").read())`, `runpy.run_path(...)`, an import from that folder). The run then bypasses the skill's checks: whether the skill is switched on, its own declared secrets and network, and its hash-bound "Always allow". The maintainer: "run python can find if it's part of a skill because of folder structure and rely then on skill_run, it can verify if the skill is enabled", with "DRY > SOLID > KISS respected".

**Decision.**

1. **One recogniser, next to `within`.** It lives in `skills_run.rs` (Tauri-free, pure over the skill folders Writer lists) and answers which skill's script a `run_python` call runs. It recognises exactly two shapes:
   - **The same text.** The call's `code` equals a skill script's bytes, after normalising line endings and trailing whitespace. Any other difference is not a match: an edited copy is the agent's own code.
   - **A reference to the file.** A path in the call's `files`, or a string literal in `code` that resolves to a file under a skill's `scripts/`. It is resolved against the vault and checked with `within`, so it is the same rule as the shell catch.

   The reference shape covers every way Python can run that file. The maintainer, 2026-12-03: "covering better all cases for python script in skill and have the same validation etc ... as the skill". The cases:
   - `exec(open(p).read())`;
   - `runpy.run_path` and `run_module`;
   - `subprocess`, `os.system` or `os.exec*` running `python`, `uv` or the file at `p`;
   - an import through `importlib` or `__import__`, or after adding a skill's `scripts/` folder to `sys.path`;
   - a `Path(...)` or `os.path.join` built from literals;
   - a `files` entry under a skill folder.

   Each case is one row of a single data table of test vectors, which the shell gate reuses. The matching reads literals only and never evaluates the code: a path it can't read is not a match.

   The planned shell gate uses this same function. There is no second list of skill folders, no second path rule and no fuzzy matching.

2. **The run goes through `skill_run`'s one path, never a copy.** The Python feature does not name the Skills feature. It asks a provider point, `agent.skill-script` (registry `features/points.rs`, declared in `agent/api.rs` like `agent.user-skills`), which the Skills feature answers.
   - With Skills off, the point has no answer and `run_python` behaves as today.
   - A match is decided by the Skills feature, with the same checks as `skill_run`:
     - **A skill that is switched off** is refused: "`<name>` is switched off in Settings > Agent > Skills".
     - **A skill that is invalid** is refused with its findings.
     - **A script that isn't Python** is refused with the existing finding.
   - Otherwise the call runs as `skill_run` of that skill and script. That brings the skill's card and its hash-bound "Always allow", only the skill's own declared secrets, and its declared network.
3. **Same text: run it as `skill_run`, without the agent having to retry** (the same rule as the Python interception in the shell). The run takes no arguments, because none can be read from pasted code. The result begins with one line: "Ran as skill_run of `<name>` (`<script>`); call skill_run next time." Secret names that the call passes and the skill does not declare are refused, never added.

   The first line says what happened (refined after review, 2026-12-03):
   - **Ran:** "Ran as skill_run of `<name>` (`<script>`); call skill_run next time."
   - **Waiting on the skill's card:** "This is `<name>`'s script (`<script>`): it runs as skill_run once the user approves the card. After they answer, call skill_run skill=`<name>` script=`<script>`."
   - **Refused:** "Not run: `<name>`'s script (`<script>`) goes through skill_run, which refused it: <reason>".

4. **A reference to the file: refuse with the exact redirect.** The code around the reference may pass arguments or change state, and Writer can't read those reliably. So the answer is "This runs `<name>`'s script: call skill_run skill=`<name>` script=`<script>` args=[…]". Nothing runs.

**Why this split (DRY > SOLID > KISS).**

- **DRY:** one recogniser for `run_python` and the shell gate, one `skill_run` path and one approval store.
- **SOLID:** Python asks a point and doesn't depend on Skills; Skills owns its checks; off degrades to today's behaviour.
- **KISS:** two exact shapes, no heuristics about what the code "means".

**Non-goals.**

- Catching code the agent wrote itself that does what a skill does. The `/jira-api` case was this: the agent wrote new Python against Jira. That case is covered by guidance (the tool-routes ADR addendum of 2026-12-03) and by "Migrate N skills".
- Passing arguments into pasted code.

**Implementation plan.**

- **Affected paths:**
  - `src-tauri/src/skills_run.rs`: `recognise`, with shared test vectors in `shared/skill-script-vectors.json` if the shell gate's TypeScript twin needs them, otherwise Rust tests;
  - `src-tauri/src/agent/api.rs` and `features/points.rs`: the `agent.skill-script` point;
  - `features/python/rust/ipc.rs`: ask the point before running;
  - `features/skills/rust/`: answer it through the existing `skill_run` handler;
  - specs: `SPECs/agent-skills-spec.md` "Running a skill's script" and `SPECs/agent-python-sandbox-spec.md`.
- **Avoid:**
  - a second skill-folder walk;
  - the Python feature importing Skills;
  - running a match through any path other than `skill_run`'s.

**Verification.**

- [ ] The same text as an enabled skill's script runs as `skill_run`: the skill card shows, its Always allow applies, only its declared secrets are used, and the result's first line says so.
- [ ] An edited copy runs as plain `run_python`.
- [ ] A reference to a skill script, through `exec(open(...))`, `runpy.run_path`, `files` or an import path, is refused with the redirect, and nothing runs.
- [ ] A switched-off or invalid skill is refused with its reason.
- [ ] With Skills off, `run_python` is unchanged.
- [ ] Secret names the skill doesn't declare are refused.
- [ ] No import of `features/skills` from `features/python`, checked by the boundary test.

## Addendum (2026-12-03, decided with the maintainer): an enabled skill without secrets runs without a card

**Trigger.** The maintainer: "If a skill is made to be run and enabled, do we need to go as far as asking for approval if there is no secret involved? If no secret is linked, it should be auto approved since the user did have the skill loaded in the settings and that for all args. Now for skills that required secret, we should be clear we're asking for approval because of secret usage, and still let the user keep it fully approved for the skill if they desire for all args as today."

**Decision.**

1. **No secrets: no card, for any arguments and any `files`**, as long as three things hold:
   - the skill is switched on in Settings > Agent > Skills;
   - it is valid;
   - **its files are exactly what the user last approved.**

   The skill's declared network still applies. Python Online in Settings still gates a networked skill.

2. **What the user approved** is a recorded skill hash (`skills_run::skill_hash`, the same hash an "Always allow" binds to), kept per skill and project in the keychain document beside the allowances (`run_allow.rs`). It is never a file the agent's shell can write. It is recorded:
   - **when a write lands through an approved review card** (`skill_create` or `skill_update`);
   - **when the user saves a skill file in Writer's editor**, through Writer's one save path, which counts as the user's own edit;
   - **once, when this ships**, for every skill that is switched on at that moment. The maintainer curated the current skills by hand.

   Any other change gives a different hash: an edit by the agent's file tools or shell, or an edit from another program. The next run then shows one card, "`<name>` changed since you approved it", with "Always allow this skill, any arguments, until it changes". Approving it records the new hash.

3. **With secrets: the card stays, and says why.** Its heading reads "`<name>` uses your secrets `<A>`, `<B>`: approve this run". "Always allow this skill, any arguments, until it changes" stays exactly as it is today: per skill and project, bound to the hash, never on the shell route (tool-routes ADR D4).
4. **Turning a skill off revokes its trust.** Its recorded hash is dropped, and turning it back on records the hash at that moment. A user who switches a skill on in Settings is approving what they see.
5. **One decision function**, in the Skills feature, answers "card or not" for `skill_run` and for a `run_python` call recognised as a skill's script. Both routes ask it, so the rule is one rule.

**Non-goals.**

- Auto-approving a run that uses secrets.
- Auto-approving a run whose skill changed outside a review or Writer's editor.

**Refined after the security review (2026-12-03, decided by the lead).** These points override the plan below where the two differ.

- **Trust is what a card showed, fixed when the card is made.**
  - A run card's grant carries the skill's content hash at the moment the card was made. A write card's grant carries the hash after the planned write.
  - The grant is applied when the user approves. The folder is never hashed again afterwards.
  - The run's digest includes that hash, so any change between the card and the retry makes a new card.
  - A card asking to trust a skill lists every file the hash covers: `SKILL.md` and all of `scripts/`.
- **A save re-trusts only what Writer wrote.**
  - The grant keeps a list of each covered file and its digest.
  - A save from Writer's editor re-trusts the skill only if two things hold: every other covered file still matches that list, and the saved file's bytes are the bytes Writer wrote.
  - Otherwise nothing is recorded. A folder that isn't trusted becomes trusted only through a card or the switch.
- **Two reasons, two texts.** A skill that was never approved says "`<name>` isn't approved yet". "`<name>` changed since you approved it" is only for a skill whose approved files changed.
- **The one-time seed runs only over an existing keychain document that has no marker.** A missing document is a fresh install: the marker is set and nothing is trusted.
- **Turning a skill off also drops a secrets skill's Always allow.** For a global skill, its grants are dropped in every vault.
- **Trust is bound to the content hash** (`SKILL.md` and `scripts/`), not to `skill_hash`, which also covers the files a run stages. So "any `files`" holds.

**Options considered** (asked with the maintainer, 2026-12-03).

- **Trust what the user approved (chosen).** There is no card while the skill's hash is one the user approved. This keeps the maintainer's "no prompt for an enabled skill without secrets" and closes the one real hole: the agent's own file tools (Edit, Write, the shell) change a skill without any card, and a networked script edited that way would otherwise run with no prompt. Cost: one card after any change made outside a review or Writer's editor.
- **Trust every enabled skill.** This is the simplest, but an agent edit to a networked skill's script runs unprompted. That is arbitrary network code with no person in the loop. Rejected.
- **Trust enabled skills offline only.** This is safe, but a networked skill without secrets still asks on its first run, against the maintainer's intent. Rejected.

**Consequences.**

- Good: the maintainer's enabled skills without secrets (a note renderer, a local report) run straight away, with any arguments.
- Good: a skill with secrets asks for a reason the card states, and "Always allow" keeps that card away for that skill.
- Bad: an edit made in another editor, or a `git pull` that changes a skill, shows one card on the next run. That is accepted: the change was not approved in Writer.
- Risk, accepted: a community plugin runs in Writer's webview and can call Writer's save command (ADR 2026-11-13), so it could save a skill file and have it trusted. Plugins already run with the app's full command access in a vault the user trusts. Restricted mode is the guard, and this adds no new reach.
- Follow-up: the Settings > Agent > Skills list shows "Trusted" or "Changed: asks on next run" on each skill row, through the same store.

**Implementation plan.**

- **One store, no new one.** The trust record is the existing run allowance (`features/skills/rust/run_allow.rs`, `Grant` over `plugin_secrets::SkillRun`, in the keychain document, keyed by vault and skill folder, bound to `skills_run::skill_hash`). A no-secret skill's trust is a grant with no secrets, recorded automatically at the three moments in point 2. "Always allow" for a skill with secrets is the same grant, recorded by the user's tick. There is no second file or table.
- **One decision.** `features/skills/rust/core.rs` (or the module `skill_run`'s approval lives in) gets one function, `needs_card(skill, hash, secrets, route) -> Option<CardReason>`. It returns `None` for a no-secret skill whose current hash has a grant; `Changed` when a no-secret skill's hash has no grant; `Secrets(names)` for a skill with secrets that has no grant, or on the shell route. `skill_run` and the `agent.skill-script` answer (`features/skills/rust/script.rs`) both call it.
- **Recording points:**
  - the approval of a `skill_create` or `skill_update` review (`review.rs` / `write.rs` apply): record the grant for the hash just written, when the skill declares no secrets;
  - Writer's editor save: the watcher observer the Skills feature already has (`vault_events`) records a grant when a save of a file inside a skill folder came from the app's own write path (`commands/fs.rs` `write_file`). Self-write detection (`watcher.rs`) is what tells an app save from an outside one. A change the watcher did not attribute to the app records nothing;
  - the switch in Settings: turning a skill on records a grant, and turning it off drops it (`skills_state.rs`, `skills_store.rs`);
  - the first start after this ships: a marker in the keychain document (`skill_trust_seeded`), set once, records a grant for each skill that is switched on.
- **The card** (`features/skills/web/components/skill-cards.tsx`) shows the reason: "`<name>` uses your secrets `A`, `B`: approve this run" or "`<name>` changed since you approved it". The checkbox "Always allow this skill, any arguments, until it changes" is unchanged and is never offered on the shell route.
- **Patterns to avoid:**
  - trust read from any file in the vault or the app data folder;
  - a second hash or allowance store;
  - deciding trust in the Python feature (it asks the point);
  - recording trust for a change the watcher cannot attribute to the app.
- **Specs:** `SPECs/agent-skills-spec.md` "Running a skill's script" and the Settings section.
- **Order:** after the `run_python` recognition lane and the chat-bound reviews lane land. This lane edits the same files.

**Verification.**

- [ ] An enabled, unchanged skill without secrets runs with no card, whatever its arguments and `files`.
- [ ] After the agent edits its script with a file tool, the next run shows the "changed since you approved it" card. Approving it records the new hash and runs.
- [ ] A save in Writer's editor re-trusts the skill.
- [ ] A skill with secrets always shows the card with the secrets heading, unless it has the hash-bound Always allow. On the shell route, Always allow is never offered.
- [ ] Switching a skill off and on again re-records its hash.
- [ ] The first start after this ships trusts the skills that are switched on, once.
- [ ] Nothing the agent's shell can write decides trust (sentinel test: a forged file in the app data folder changes nothing).

## Addendum (2026-12-17, decided with the maintainer): a skill declares how long its runs may take

A skill whose script needs minutes could never finish: every `skill_run` had the fixed 30 s default, and a stopped run writes nothing. Decided: a skill's run time is a reviewed property of the skill, `metadata.writer-timeout` (whole seconds, 1 to `pysandbox::MAX_TIMEOUT_SECS`, absent is 30), checked by the one validator with `pysandbox::parse_timeout`'s bounds (a bad value is the finding `timeout`, never clamped). The agent sets it with `run_timeout` on `skill_create` / `skill_update`; the card shows it when it is not the default. `skill_run` takes no `timeout` (refused like any unknown argument); a per-call override was considered and rejected by the maintainer. The time is not added to any approval: it is part of `SKILL.md`, which the content hash and the cards already cover, so a hand edit of it asks once like any edit, and a remembered approval of an unchanged skill holds. `run_python`'s own `timeout` stays the call's; the most for both rises to 30 minutes (1800 s). Every wait that must outlast a run derives from the constant (`app_run::RUN_WAIT`, the `skills:write` timeout). Spec: `SPECs/agent-skills-spec.md` "A skill's run time".

With a 30-minute most, a run must not outlive the chat that asked for it: every in-app run of a chat (`run_python` online, `skill_run`, `skill_update`'s `code`) runs on a token that is a child of both the Python scope's token and the chat's own (`Session` owns it, `ChatHandle::run_token()` hands it out; no global table), fired when the chat ends (closed, its window closed, its vault left), so the run is killed the way its timeout kills it and applies nothing; a run of a chat already ended is refused before it spawns, and a run whose call is dropped is killed unless it moved to the late path. An idle end of the chat's process or a reload is not its end: a late run goes on and its answer restarts the chat. Decided with the maintainer the same day: Stop stops every run in flight for the chat (the turn's and any late one), with nothing written and no late note, and the chat goes on; and "allow for this chat" / "always allow" for `run_python` keep covering any timeout. `writer-timeout` is a guarded key, so `run_timeout` is its one write path. Runs the `writer` CLI executes itself are not stopped by a chat close (no portable parent-death mechanism); the spec states the limit. Spec: `SPECs/agent-python-sandbox-spec.md` "A chat's runs end with the chat".

## Addendum (2026-12-20): the socket frame is 1 MiB MessagePack

The "socket message at 64 KiB" in the 2026-12-03 addendum above is historical: ADR [2026-12-20](2026-12-20-move-the-cli-to-app-socket-to-length-prefixed-messagepack-with-one-typed-command-framework.md) moved the CLI-to-app socket to length-prefixed MessagePack frames of at most 1 MiB (`ipc::protocol::MAX_MESSAGE_BYTES`), refused before allocation (`too_large`), with `files` a named map rather than a JSON string inside JSON. The 64 KiB `SKILL.md` limit and the 256 KiB per-call skill write limit (`skills_store::MAX_WRITE_CALL_BYTES`) are unchanged.
