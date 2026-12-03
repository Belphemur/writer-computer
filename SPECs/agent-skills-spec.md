# Skills: vault and project skills under Agent

Status: implemented in code, not run in a real window (see "Not verified"). ADR: [2026-12-02](../docs/decisions/2026-12-02-manage-vault-and-project-skills-in-a-skills-feature-under-agent.md), with its mockup. Builds on [`managed-vault-skills-spec.md`](managed-vault-skills-spec.md) (Writer's own bundle and `SkillsAdapter`) and [`agent-python-sandbox-spec.md`](agent-python-sandbox-spec.md).

Code: `apps/desktop/features/skills/` (feature `skills`, `parent: agent`), Tauri-free core in `src-tauri/src/` (`skills_spec.rs`, `skills_state.rs`, `skills_store.rs`, `managed_skills/user_dir.rs`, `agent/skills.rs`).

## Storage

- A skill is `<root>/.agents/skills/<name>/SKILL.md` plus the optional `scripts/`, `references/`, `assets/`. `<root>` is the vault or a project folder; the home's `.agents/skills` is the global place.
- Format: the [Agent Skills specification](https://agentskills.io/specification).
- `.claude/skills` is **native**: Claude loads it itself, so Writer never switches or gates it. It is listed (badge `.claude`), read with the lenient old loader, and offers Move to .agents.
- Secrets are named in the front matter `metadata` map: `writer-secrets: "JIRA_TOKEN JIRA_SITE"`. An agent-made skill has `writer-created-by: agent`. Values are never in a file.

## Validator (`skills_spec.rs`)

The one validator; the form, the tools, the list and the loader call it (the web form through `skills_check`). Vectors: `shared/skills-spec-vectors.json`, read by the Rust tests and the web display test.

- name: 1-64 characters, `a-z0-9` and single hyphens, no leading or trailing hyphen, equal to the folder name;
- description 1-1024; `compatibility` at most 500; `metadata` strings to strings.
- An error means the skill is not loaded. The hint `no-script` ("Instructions only: a script would make it repeatable") is added only when there is no error and no `scripts/`.

## On and off

- Vault and project skills: `.writer/skills.json`, `{"version":1,"off":["<vault-relative skill folder>"]}`, atomic, one write path (`skills_state::set_vault`). Missing file: all on; a new skill is on.
- Global skills: `skills/global-off.json` in the app data dir (names), per device.
- SKILL.md is never edited for a switch. A linked `.writer` folder is refused.

## Reach

- The feature answers the agent's point `agent.user-skills` with the switches. No answer (feature off, or its parent) means `.agents/skills` is neither listed nor handed over. Switched off or invalid global skills are reported too (`denied`), so a backend that scans `~/.agents/skills` itself can be told not to use them.
- At chat start the agent core builds `agent-skills/user-<run>-<fp12>/` in the app data dir: `skills/<name>` symlinks to each switched-on, valid skill (project, vault, global; never shadowing a bundled name) and, for Claude, a plugin manifest named `skills`. The folder is named by this run and a hash of its list and never changes; the startup sweep removes only the folders of other runs, so it cannot race a chat start in this one. Nothing is written into a vault.
- `SkillsAdapter::launch_user_skills`: Claude gets a second `--plugin-dir` (names `skills:<name>`); OpenCode gets paths in its config `skills`. The bundle comes last, because OpenCode keeps the last of two names.
- Probed against a real `claude` 2.1.333 (fresh HOME, synthetic plugins, no login; `agent/fixtures/claude-init-user-skills.json`): a symlinked skill folder inside `--plugin-dir` loads, two `--plugin-dir` flags both load, a plugin named `skills` does not clash with `writer`. Delivery by links stays.
- **A chat keeps the skills it started with.** True for Claude. **Exception, OpenCode:** one server serves every chat of a vault, so its `skills` paths are the vault's and the switched-on global skills, plus the switched-on project skills of every project with a live chat on that server, rebuilt on each chat start and stop. A chat can therefore see the skills of a sibling chat's project until that chat stops. The bundle is still last.
- OpenCode also loads `~/.agents/skills` itself: for each global skill that is off or invalid and not handed by Writer, every agent's rule list gets `{action: "skill", resource: <id>, effect: "deny"}` after the head of the list (`config::build` stays pure; the list comes with the start).

## Settings > Agent > Skills

Scope tabs All / Vault / Global and search, groups by place (one per project), per skill the switch and a menu (Open SKILL.md, Reveal, Move to .agents, Delete to trash), findings in the danger colour or grey, Writer's skills read-only ("Follows its feature"). The New skill form: name, description, where, instructions, folders (a `scripts/run.py` starter), secrets (stored name, or a password field), and "Ask the agent to write it". Commands: `skills_inventory`, `skills_check` (names of secrets only, never a value; answers the findings and the validator's limits, counted in characters), `skills_create`, `skills_delete`, `skills_move_to_agents`, `skills_set_enabled`, `skills_secret_names`, `skills_review_get`, `skills_review_answer`. Settings Delete and the card's Delete both trash a link itself. `skills.json` has one process-wide writer, and a project's move or delete re-keys it with the icons (`vault_events`).

## The agent's tools

`skill_list` (reads), `skill_create`, `skill_update` and `skill_run` (writes, `approves_in_app`: the backend never asks, in any mode; Claude lists them in `--allowedTools` for the main agent only, OpenCode answers `once`, Plan mode and read-only roles never get them). No tool deletes or switches off. No tool has a parameter for a secret value; `skill_run` has none for a secret at all.

### Approval, in the app

The call goes over the CLI-to-app socket (`skills:write`, `skills:run`; a call is at most 64 KiB in all, and a larger one is refused with a message that tells the agent to split the skill over several `skill_update` calls; the store's own caps, 40 files, 256 KB a file and 1 MB a skill, are what a skill may grow to over those calls, and both tool descriptions and `writer-skills` say so). The app computes the digest of exactly what would be written or run (`Plan::digest`), and without an approval for it records a **review** and answers `Waiting for the user to review...; call again with the same arguments after they answer`. The card (`skills_review_get`) shows the place, every file in full (an update shows the resulting SKILL.md), the secret names, and for a run the script, the arguments and whether it uses the network. Approve (`skills_review_answer`) mints a one-shot ticket bound to the vault and that digest (10 minutes; a card lives 30; at most 32 cards); the retried call recomputes the digest, consumes the ticket and writes. A changed argument is a new review. Another vault cannot answer a card. The backend's permission mode is never consulted: nothing happens without a ticket.

- **Automatic** (`agent.skills.auto-create`) skips the card only for a create or update of an agent-made skill that names no missing secret and does not touch a skill the user wrote. A missing secret, or a skill the user wrote, always asks.
- The typed values of a secret the card names (a secret not stored yet) go from the card to the app (`secret_confirm::save_from_card`: a native dialog the webview cannot press, granted to exactly `[agent]`, the agent's rules from `shared/secret-rules.json`); the card, the answer and the logs name the secret only. `skills_secret_names` lists the stored names granted to Agent. Values never come back.
- A ticket is bound to the chat that approved it. The card answers with its chat's id (the transcript's `ChatIdContext`); the call's chat is resolved by the app, never taken from a client's argument: `Call::chat`, the MCP server's `chat` argument for Claude and the one running chat for OpenCode's shared server, refused when none or several run. A ticket from chat A is not spent by chat B or by a call with no chat; an approval that cannot say its chat mints nothing.

### Writes

`skill_update` patches only the fields it is given in the front matter (`index/patch.rs`), so `allowed-tools`, `license` and `disable-model-invocation` survive byte for byte. A place must be the vault or a project of `agent::project::list`; `.claude`, `.writer` and plain notes folders are refused. A folder that is a link is never written through. An update is staged and swapped, and rolls back whole when it fails. The write path keeps the result's structured outcome (`writer-skill <json>` as the last line of the text, `shared/skill-outcome-vectors.json` read by both sides): the card reads the folder from it, never from prose.

### Running a skill's script

`skill_run` is the one way a skill's scripts run: `skill` (name), `script` (a plain path under `scripts/`, `.py` only; anything else gets the finding "Writer runs Python skill scripts only; this one cannot run"), `args`, `place` when a name is in two places, `files` (vault files it may read). The skill must be on and valid. The script must be a plain file inside the skill's folder: a link anywhere in its path is refused (`fs_entry`), never followed, so what is hashed is what runs.

- **What the approval covers.** The run digest is the exact bytes of the script, the arguments, the bytes of every file the run stages (`pysandbox::inputs_digest`, the staging rules of a run), the secrets and the network. The card shows the script in full, the arguments and the files it reads (`reads`).
- **Always allow** is per skill per vault, bound to a hash of `SKILL.md`, every file of `scripts/`, the run file's bytes and the staged files' digest, and **not** to the arguments: a skill's arguments legitimately change from run to run, and the dialog and the card say "Always allow this skill, with any arguments, until it changes". Editing any of the hashed bytes asks again. A skill that cannot be hashed whole (a link in `scripts/`, more than 200 files or 4 MB) has no hash and so no Always allow: it asks every time. The allowance is a typed field of the system keychain's one secrets document, `skill_runs: {"<key>": {hash, vault, project, folder, secrets}}` (`plugin_secrets.rs`, written only through `skill_runs_edit`, the document's one commit), with its own cap (200) outside the secrets' 256. It is never a file in the app data folder, which the agent's shell can write, and never a pseudo-secret: no plugin API and no `feature_secret_*` can write it. The key is a hash of the vault and the skill's folder (no path in a key or a log). Settings > Agent > Skills lists the entries ("Allowed to run": the skill and its project) with Revoke, through the same write path. Deleting a skill drops its entry and a move or rename re-keys it (`vault_events::Follower`, registered by the feature; the CLI process has none, and an entry whose skill folder is gone is not listed); turning Agent off for a secret a skill declares, or deleting that secret, drops the entries of the skills that declare it. Remembering it asks in a native dialog; declined, the run is approved once and the card says "Allowed once".
- **The run** is the app's own and runs on what was approved: it stages the files itself and refuses to go on unless their digest is the approved one (`Request.staged_digest`), before anything executes. (`pysandbox::app_run`, shared with `python:run_online`, one `RUN_WAIT` of 600 s for both sockets' commands): the Python feature's scope owns its processes, the interpreter is `python -I <script> <args...>` with the script unmodified (`Request.args`), the answer is scrubbed and capped, a skill that declares `metadata.writer-network: online` follows the Python online setting and the Linux refusal. The secrets are the skill's own `metadata.writer-secrets` only, looked up by `app_run::values` (granted to Agent, the rules again at read time, the Keychain) and scrubbed from the answer.
- `skill_create`, `skill_update` and `skill_run` are `mcp_only`: a shell (`writer skill_run`) is refused, the tools are served by the agent's MCP server only. The app itself cannot tell an MCP call from a socket request a shell makes by hand, so for OpenCode, whose shared server has no chat argument, a call without a chat is routed to the one running turn as before (Claude's MCP server always names its chat).
- The shell refusing a skill's script files is the gate of ADR 2026-12-02 "Gate every agent shell call"; `skills_run::within` is its seam and it is not built here.

After a finished write the chat shows the "Skill created" card (Open, Switch off, Delete; Delete trashes a linked folder's link, not its target). The pane reaches the cards through the `agentToolCards` point (a card by command), never by import.

### Residual risks

- On Linux any process of the user's session can read and write the Secret Service item, the agent's shell with `secret-tool` among them: the allowances, the approvals and the secret values share that exposure (macOS keychain items are per app). The digest of a review and the hash of an allowance are the guards that remain, and the sandbox that runs the script.
- The chat binding keeps honest chats from spending each other's tickets; it is not authentication, because the chat id travels in the request. The digest of exactly what runs is the real guard.
- Two OpenCode turns running at once are refused ("can't tell which chat asked"); a skill tool call waits for the other turn to end.

## Guidance and the setting

While Skills is live the Writer system block and the MCP `initialize` answer carry a paragraph: complex or repeated work belongs in a skill; check `skill_list` and prefer updating; run a skill's script with `skill_run`, never from the shell; a write first asks, call again after the answer; tell the user the name and place. The setting `agent.skills.auto-create` (`suggest` default, `automatic`) changes the ending: offer in one line, or create without offering first.

## Off

Skills off: no user skills in any chat, no page, no tools or guidance; Writer's bundled skills follow their own features. Agent off turns Skills off. `writer-skills` is a managed skill contributed by the feature (bump `BUNDLE_VERSION` on a text change).

## Not verified

A real Claude or OpenCode chat loading a user skill and calling the four tools in each permission mode; the review card, the native dialogs and a skill run in a real window; OpenCode's own `.agents` scan beside the `skills` paths and its deny rules (probed only against a hand-written config); the `Always allow` dialog text.
