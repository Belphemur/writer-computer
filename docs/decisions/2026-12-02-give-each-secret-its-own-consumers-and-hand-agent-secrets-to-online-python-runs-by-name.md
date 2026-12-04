---
status: accepted
date: 2026-12-02
decision-makers: Writer maintainers
---

# Give each secret its own consumers, and hand agent secrets to online Python runs by name

Refines [Store plugin secrets in the OS credential store](2026-11-13-store-plugin-secrets-in-the-os-keychain.md) and [Keep all plugin secrets in one Keychain item](2026-11-17-keep-all-plugin-secrets-in-one-keychain-item-and-run-plugins-without-them-when-it-is-unreadable.md); the one item and its failure behaviour stand. It extends the Python sandbox ([`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md)) and uses the nesting of [Nest a feature under its parent](2026-12-02-nest-a-feature-under-its-parent-feature-with-a-parent-field-in-its-manifest.md).

## Context and Problem Statement

An agent asked to update a Jira sprint through a Python script could not do it. The script needs an API token, and it reads that token from `~/.atlassian.key`. `run_python` has no network and cannot read outside the files it is given. `run_python_online` was not offered because the setting was off. Even with it on, no secret reaches the script: the sandbox gives it the locale, the time zone and a few fixed paths, nothing else (`pysandbox/run.rs` `narrow`). The agent ended up offering to run the script in the shell, which bypasses the sandbox.

Writer already keeps secrets safely: one Keychain item (`secrets:v2`), read once per process. But today every plugin can read every secret, and the agent can read none.

The maintainer, 2026-12-02:

> "would there be a clean way for the agent feature to inject and provide safely secrets from writer secrets without relying on a CLI?"

Then:

> "the secret module we already have could have a way to say who has access to this secret, agent, plugins, etc … if plugins are disabled, not showing it, if agent are disable, not showing it, by default off, user need to toggle it on, this can be changed anytime. Approval should be able to say always allow"

Then: "For always allow would be PER secret, per project".

The maintainer also chose two defaults (2026-12-02):

- existing secrets keep their current access;
- "Always allow" is remembered for one project.

## Decision Drivers

- **The agent never sees a secret's value.** Not in the prompt, a tool result, the transcript or a log.
- **Only the user grants access**, per secret and per consumer, and it can be revoked at any time. An agent or a plugin must not be able to grant itself access, even with shell or file access.
- **Nothing that works today breaks** (plugins that store their own keys).
- **One store and one write path** (DRY). No second secrets file, and no CLI that carries values.
- **Fail closed.** A secret that is missing, not granted or unreadable means the run is refused with a message; the script never runs without the secret it was promised.

## Considered Options

- **A (chosen):** per-secret consumer grants and per-project approvals, kept in the same Keychain document. The agent names a secret in `run_python_online`'s new `secrets` parameter. Writer puts the value in that run's environment and scrubs it from the output.
- **B:** mount key files (such as `~/.atlassian.key`) into the sandbox. Rejected: it widens the file rules outside the vault, and a file's contents cannot be scrubbed by name.
- **C:** allow the script in the shell. Rejected: it bypasses the sandbox entirely.
- **D:** pass secrets through the `writer` CLI. Rejected: values on a command line end up in process lists and shell history.
- **E:** keep grants and approvals in an app-data JSON file. Rejected: an agent with shell access could edit it and grant itself access.

## Decision Outcome

Chosen: **A**.

**Storage: the secrets module relies fully on the OS keyring.** Values, `access` grants and `approvals` live only in the one item Writer keeps through the `keyring` crate (the macOS Keychain; the Secret Service on Linux), in `plugin_secrets.rs`. There is no file, no app-data JSON, no SQLite row and no fallback store for any of them, and nothing is cached on disk. In memory, Writer keeps only the per-process cache that already exists, and an open `ask_user_for_secret` request (name, reason, hint; never a value). If the keyring cannot be read or written, agent secrets fail closed: the run or the save is refused with a message, and nothing is written anywhere else.

1. **Consumers.** A consumer is something that may read secrets: **Plugins** (the Obsidian plugin host's `app.secretStorage`) and **Agent** (online Python runs). Each is declared once in a registry and contributed by the feature that owns it, so a later consumer is one more entry. A consumer whose feature is off is not shown, and while it is off it cannot read any secret.
2. **Grants, in the Keychain document.** The one item gains an `access` map, `{"<secret id>": ["plugins", "agent"]}`, in the same JSON document, written through the same single write path.
   - A secret with no `access` entry has the access it has today: a secret that already exists, or that a plugin creates itself, keeps **Plugins**.
   - A secret the user adds by hand starts with every consumer **off**.
   - Plugins can still create and read the keys they own, as today. A plugin cannot grant itself the Agent consumer, or grant any consumer to another key.
3. **Settings > Secrets.** Each secret shows one toggle per consumer that is on (Plugins, Agent). A toggle changes at once, and the value is never shown.
   - A secret the agent may use has an env-shaped name: `^[A-Z][A-Z0-9_]*$`, such as `JIRA_TOKEN`.
4. **`run_python_online` takes `secrets`.** This is a list of secret names. Every name must exist and be granted to Agent, or the call is refused before anything runs, with the missing names listed.
   - Writer reads the values at the moment of the run, in the app process. It sends them over the existing CLI-to-app socket to the `writer mcp` that asked; they are never written to disk.
   - The values are set in that run's environment only (`os.environ["JIRA_TOKEN"]`).
   - `run_python`, the offline tool, refuses `secrets`, since a script with no network has no use for one.
5. **The approval card** names each secret the run will use ("uses JIRA_TOKEN"). It offers **Allow once**, **Always allow**, and **Deny**.
   - **Always allow** is remembered **per secret, per project**: online runs in that project that use only already-approved secrets stop asking. A run that adds a new secret asks again.
   - The approvals live in the same Keychain document (`approvals: {"<secret>": ["<project canonical path>"]}`), so neither the agent nor a plugin can write them.
   - Settings > Agent > Python sandbox lists them and can revoke each one.
   - A run with no secrets keeps the current rule (ask every call), plus the same Always allow for the project.
6. **Output is scrubbed.** Before stdout and stderr go back to the agent, Writer replaces each secret value used in the run with `[NAME]`. Values shorter than 8 characters are refused as agent secrets, so scrubbing never mangles ordinary text.
7. **Logs and errors** carry secret names and counts only, never values or the project path.
8. **The skill.** `writer-python` documents `secrets` and tells the agent: never look for key files; ask the user to add the secret in Settings and grant it to Agent.
9. **Phase 2 (later, a separate change): enforce hosts.** Each agent secret gets the hosts it may be sent to (`*.atlassian.net`). A run with secrets sends its traffic through a small Writer proxy that allows only those hosts. Until then, the card says that a secret could be sent to any host the script reaches.

### Consequences

- Good: the Jira script works with `secrets: JIRA_TOKEN`, without a key file, the shell, or the value in the chat.
- Good: plugins can no longer read a secret the user did not grant them, once it has an `access` entry.
- Good: neither an agent nor a plugin can grant itself access or approve itself, because grants and approvals live in the Keychain.
- Bad: before phase 2, a granted and approved secret can be sent to any host the script reaches. Mitigations: the card names the secret, and approvals are per project.
- Bad: scrubbing catches exact values only. A script that encodes the value before printing it is not caught. Phase 2 and the approval are the real guards.
- Neutral: the Keychain document keeps version 2, and the new keys are optional. An older Writer ignores them.

## Implementation Plan

- **Affected paths:**
  - `src-tauri/src/plugin_secrets.rs` (the `access` and `approvals` maps, typed accessors, the default rule for entries without `access`, through the one write path);
  - a Tauri-free consumer registry beside it (`features::secrets`);
  - the plugin host's `secretStorage` bridge (checks the Plugins grant);
  - `features/python/rust/` (`secrets` on `run_python_online`; the refusal; reading values in the app and sending them over the CLI socket; the env of the run in `pysandbox/run.rs`; the scrubber; the approval scope);
  - `features/agent/web/components/permission-card.tsx` (secret names, Always allow per secret);
  - Settings (`src/components/settings-panel/secrets-section.tsx`, `secret-form.tsx`, the Python sandbox sub-page);
  - the `writer-python` skill (bump `BUNDLE_VERSION`);
  - `SPECs/agent-python-sandbox-spec.md` and the plugins spec's "Plugin secrets".
- **Patterns to follow:**
  - the single Keychain document and its cache rules;
  - the existing permission card and its neutral "Always allow" conversion;
  - the CLI-to-app socket;
  - `fs_entry` and confinement in the sandbox;
  - errors without values.
- **Patterns to avoid:**
  - any secret value in argv, a file, a log, an event or a tool result;
  - grants or approvals outside the Keychain;
  - a consumer named in core code (use the registry);
  - mounting key files.
- **Order:** this needs the parent nesting (the Python sandbox under Agent) first.

## Verification

- [ ] Grants: a hand-added secret starts with no consumer; an existing or plugin-created one keeps Plugins; a toggle takes effect at once; a consumer whose feature is off is hidden and reads nothing.
- [ ] A plugin reading a secret not granted to Plugins gets nothing. A plugin cannot change grants.
- [ ] `run_python_online` with an unknown or ungranted secret is refused before running. `run_python` with `secrets` is refused.
- [ ] A granted secret reaches the script's environment and appears in no tool result, log line, event or transcript. A printed value comes back as `[NAME]`.
- [ ] The card names the secrets. Always allow is remembered per secret per project; a new secret asks again; revoking one in Settings makes it ask again.
- [ ] Grants and approvals are in the Keychain document; editing app-data files grants nothing.
- [ ] Tests use a fake Keychain backend and a fake sandbox. No real key and no real network.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` pass.

## Addendum, 2026-12-02: the agent can ask for a secret

The maintainer, the same day:

> "We should also provide as part of our plugin / tool way for agent to ask for secret value to be added, like when making a new script, that the frontend can be trigger to show a clear way to input a secret with the explanation about it. … I think IPC better, since CLI triggering a UI element feels iffy and bad seggreation of access."

**The rule: the agent never sees the secret. Only Writer does.** The value goes from the user to Writer and from Writer into an approved run's environment. It is never returned to the agent, never in its context, a tool result, the transcript, the chat note, an event or a log. The agent only ever handles the name. This sentence is said in three places, in these words or nearly: the `ask_user_for_secret` tool description, the card ("The agent never sees this value. Only Writer stores it."), and the `writer-python` skill.

1. **Two new tools on Writer's MCP server,** served to every backend (Claude and OpenCode) like the Python tools, and only while the Python sandbox is live:
   - `list_secrets`: the names of the secrets granted to Agent, with the ones already approved for this project marked. Never a value.
   - `ask_user_for_secret`: `name` (env-shaped, `^[A-Z][A-Z0-9_]*$`), `reason` (one or two sentences the user reads: what the script does with it) and an optional `hint` (where to get it, such as "Atlassian > Account settings > API tokens"). It needs no approval card of its own, because its only effect is a form the user answers.
2. **The path is IPC, not a CLI command.** `writer mcp` sends the request over the authenticated CLI-to-app socket as a feature IPC command (`Feature::ipc_commands`), and the app hands it to the chat that started that MCP server. Writer passes the chat id in the server's arguments when it wires the server for a session. No `writer` shell command can open the form or carry a value. A request whose chat is gone, or no longer the chat's live session, is refused.
3. **The form is a card in that chat,** in the same place as the approval cards:
   - It shows the name, the agent's reason and hint, labelled as written by the agent.
   - It has one password field, never echoed, never put in the transcript or the chat note.
   - It shows what saving does: the secret is stored in the Keychain and granted to Agent, and it is sent to the network only in online runs you approve.
   - Its buttons are **Save** and **Not now**. If the name already exists, the card offers to grant it to Agent or to replace it.
   - The value goes from the card straight to the one Keychain write path (`plugin_secrets.rs`). It never reaches the agent, the event stream or a log.
4. **The tool returns at once**, because a request has a 5 s limit and the user may take longer. It says "Asked the user to add `NAME`; wait for their answer." When the user answers, the chat gets one short system line ("`NAME` was added" or "The user did not add `NAME`"). This line goes to the agent with the next turn, never with the value. The agent can also call `list_secrets` again.
5. **Limits.** At most one open request per chat; a new one replaces the old. Saving through the card is the user's grant of Agent for that secret; it is not an approval for any run, so the first online run that uses it still shows its card.
6. **The skill.** `writer-python` explains the flow: call `list_secrets`; if the secret is missing, call `ask_user_for_secret` with a clear reason and hint, and stop until the user answers. Never ask for the value in the chat, never read key files, and never put a secret in a script, a note or argv.

Verification, in addition to the list above:

- [ ] `ask_user_for_secret` from a chat's MCP server shows the card in that chat only; a request for another chat or a gone chat is refused.
- [ ] The value typed in the card reaches the Keychain document and nothing else: not the transcript, the chat note, an event, a log or a tool result (tested with a sentinel value).
- [ ] After Save, `list_secrets` lists the name and `run_python_online` with it runs after its approval card; after Not now, the agent is told and nothing is stored.
- [ ] No `writer` CLI command opens the card.

## Addendum, 2026-12-02 (2): values never leave the app; the approval shows the run

Decided by the lead after the security review of the first implementation; the maintainer can review it. It makes the rule "the agent never sees the secret" hold against the agent's own shell.

The review found three problems:

- **Values reached a process the agent could talk to.** Point 4 sent the values to the `writer mcp` that asked, over the CLI-to-app socket. Any process holding that socket's token could ask the same way, and the agent's Bash tool can read the token file. It can also read the chat id from `ps`.
- **The approval card showed only secret names.** The script, its files and its dependencies were not on it, and the app took the call's digest from the client unchecked.
- **Plugins can change grants.** They run in the same webview and can `invoke` any command (ADR 2026-11-13, no in-page sandbox), so they can call the grant and approval commands directly.

So:

1. **An online run that uses secrets runs in the app.** `writer mcp` forwards the call (code, dependencies, files, timeout, secret names) as one IPC command. The app then:
   - checks the grants;
   - computes the call's digest itself, over the code, the dependencies, the secret names and the **contents** of the staged files;
   - asks for approval;
   - reads the values from the keyring;
   - runs `pysandbox::run` with them in the run's env;
   - scrubs the output and returns only the scrubbed report.

   No IPC command returns a secret value, whatever the caller. A test calls every IPC command with a fake host holding a granted, approved sentinel secret, and checks that the sentinel never comes back.

2. **The approval card shows what will run:** the script, the dependencies and the files, as the backend card did, plus the secret names. "Always allow" stays per secret, per project. It covers a run only when every secret it names is approved for that project. The card is a Writer card, whatever the backend's permission mode.
3. **Routing is checked against the vault.** A request whose chat is not live, or whose chat belongs to another vault than the request, is refused before any approval is looked at.
4. **Grants and "Always allow" need a native confirmation.** Turning a consumer on for a secret, replacing a value from a card, and "Always allow" each need a native dialog (`tauri-plugin-dialog`, already a dependency) that names the secret and the consumer. A plugin can call the command, but it cannot answer the native dialog. "Allow once" stays in the card. The spec's residual-risk section says that a trusted plugin can still press it.
5. **A value the user types into a card goes to the Agent consumer only.** "Replace" sets the secret's access to exactly Agent, so a plugin that created the name first cannot read the new value. A plugin cannot create an env-shaped secret name (`^[A-Z][A-Z0-9_]*$`), so those names belong to the user and the agent.
6. **The rules are rechecked at read time.** A granted value shorter than 8 bytes is refused, and so is a name the sandbox sets itself (`HOME`, `TMPDIR`, `PATH`, `LANG`, `TZ` and the other variables `narrow` sets). The rules live in one shared JSON file with test cases, read by both Rust and TypeScript.

The checklist below adds to the earlier ones:

- [ ] No IPC command returns a value (sentinel test over every command).
- [ ] The card shows the script, the files and the dependencies, and the digest is computed in the app over the file contents.
- [ ] A stale chat, or a vault that doesn't match the request, is refused before any approval check.
- [ ] A grant, a replace or an Always allow without the native confirmation changes nothing.
- [ ] A plugin that pre-creates `JIRA_TOKEN` cannot read the value typed into the card.

## Addendum, 2026-12-02 (3): closing the gaps around asking for and holding secrets

The maintainer asked "What could I have missed for the security of ask_user_for_secret ?", then "Implement all of those." The lead decided the details in auto mode; the maintainer can review them.

1. **The keychain CLI is denied to the agent's shell, now.** The shell commands features replace (`McpWiring::shell_denied`) gain the OS keychain tools: `security` (any path) with `find-generic-password`, `find-internet-password`, `dump-keychain`, `export` or `unlock-keychain`, and `secret-tool` (Linux). They are denied on Claude (`--disallowedTools`) and OpenCode (deny rules), in every mode. Otherwise the agent could make macOS ask "security wants to access …", and one click would hand over the whole document. The shell gate ADR replaces these prefix denies with a real check.
2. **"Always allow" with secrets is only for skills.** An ad-hoc `run_python_online` call that names secrets gets **Allow once** and **Deny**. A run without secrets keeps the project's Always allow. Before, Always allow on a secret covered any later script in the project, and a script can send a secret to any host. Fixed code under a skill's hash can still be always allowed (`skill_run`). The card says "To allow this every time, make it a skill." This also closes the replace-then-run chain: a new value under an approved name only runs through a skill whose code you approved.
3. **The request card cannot phish.**
   - The agent's reason and hint are shown as plain text: no links, no markdown. Any URL is shown with its domain in bold, and cannot be clicked.
   - The card says "Written by the agent. It may come from something it read; check the service and the address before you paste."
   - It also says "Only add a secret you'd trust the scripts you approve with."
4. **The value is typed outside the main window.** Save and Replace on a secret card, and the value field of Settings > Secrets, open a small separate Writer window. It loads only Writer's own code and never the plugin host, so a plugin in the main webview cannot read the field or hook the call. Its value goes straight to the one keyring write path. The native confirmation stays, and the card in the chat only says what is being asked.
5. **Secrets pasted into the chat are caught.** Before a message is sent, the composer checks it against shared token patterns in `shared/secret-patterns.json`, with vectors: `ghp_`, `github_pat_`, `xox[abp]-`, `sk-`, `sk-ant-`, `AKIA`, `ATATT`, `glpat-`, PEM private keys, and long high-entropy words. On a match, a bar offers **Save as secret** (it opens the window from point 4 with the value moved there and removed from the composer), **Send anyway**, or **Edit**. Nothing is sent until you choose. The check runs locally, and the text is never logged.
6. **No request fatigue.** At most 3 `ask_user_for_secret` calls per turn, and 10 per chat. A card has **Don't ask again in this chat**, which refuses that chat's further requests with a message to the agent.
7. **A card grants Agent for that project.** A secret saved or granted from a chat's card is granted to Agent for that chat's project only: `agent_projects: {"<secret>": ["<project canonical path>"]}` in the keyring document, where no entry means all projects. A Settings toggle turned on grants every project, and Settings shows "this project only" with a way to widen it. A run in another project refuses the secret as not granted.
8. **Linux Secret Service** stays as stated in the spec: any process in the user session can read the item. There is no other store to choose there.

Verification, in addition:

- [ ] `security find-generic-password …`, `/usr/bin/security dump-keychain` and `secret-tool lookup …` are denied on both backends in every mode.
- [ ] An ad-hoc online run that names secrets offers no Always allow. A skill run does, bound to its hash.
- [ ] The card shows URLs as plain text with the domain in bold and nothing clickable, plus both warnings.
- [ ] The value is typed in a separate window that loads no plugin code (test: the plugin host is absent from that window's bundle entry).
- [ ] A token pasted in the chat box is held before sending, with Save as secret, Send anyway and Edit. The vectors cover each pattern and its false positives.
- [ ] The fourth request in a turn is refused, and "Don't ask again" holds for the chat.
- [ ] A card grant works in its project only, and Settings widens it.

Decisions made while implementing points 1 to 7 (details in `SPECs/agent-python-sandbox-spec.md`, "Holding secrets"):

- **Point 1.** The patterns start with a wildcard before the program name (`*security*find-generic-password*`), so they match any path, a wrapper (`sudo`, `env`, `xargs`, `bash -c`) and the options `security` takes before its command; a prefix rule matches none of those. They are applied with or without Writer's MCP server. Not caught by any pattern: a program name that is not written out (a variable, a glob such as `/usr/bin/sec?rity`), a copy run under another name, and a script that calls the Security framework itself.
- **Point 2.** The store refuses to write an approval for a secret and never says yes to one an earlier Writer left in the document (inert, not listed, forgotten with the secret). The "Always allow" answer no longer exists for a run's secrets (neither in the card nor in the event type).
- **Point 4.** The entry window's commands are a plugin of their own, so only its capability grants them; app commands are not ACL-gated in Writer, so what keeps the window clean is that its page loads only Writer's own code (an import-graph test) and each command checks the calling window's label. The Skills feature's New skill form and run card, and a feature's own keys in Settings > Features, still type a value in the main window: a follow-up (a test lists every password field).
- **Point 5.** Code blocks: a token with a known prefix counts everywhere, code included; the generic high-entropy rule skips fenced and inline code, hashes, UUIDs and ids right after a slash.
- **Point 7.** A card's Grant never narrows what Settings granted to every project; Settings' toggle on grants every project.

## More Information

- Phase 2 (host enforcement through a Writer proxy) needs its own ADR: what the proxy is, how the sandbox forces traffic through it on macOS, and whether it adds a dependency.
- Linux has no `run_python_online` yet. This decision applies there once it does.

## Addendum (2026-12-03, decided with the maintainer): scrub encoded forms of a secret, and every channel a run returns

**Trigger.** The maintainer: "we need to be sure we scan the output for any secret value and remove them if not already done." Today `pysandbox::secrets::scrub_stream` replaces each value's exact bytes with `[NAME]`, including across the cut between the head and tail of long output. A value printed in another form passes through, and a common case is an HTTP header the script logs. The other forms are:

- base64, standard or URL-safe, padded or not, including inside `user:token` Basic credentials;
- percent-encoding;
- JSON or Python string escapes;
- hex.

**Decision.**

1. **One scrubber, more forms.** For each value, scrub the forms a script is likely to print by accident:
   - the exact bytes;
   - URL percent-encoding, upper and lower case hex;
   - a JSON-escaped form (`\"`, `\\`, `\/`, `\uXXXX`);
   - lower and upper hex of the bytes;
   - base64, standard and URL-safe, with and without padding. The value is encoded at each of the 3 byte alignments and the stable inner run of each is matched, so a value inside a longer base64 string (`base64("user:" + token)`) is also caught.

   Each form gets the same `[NAME]` placeholder. The longest match wins. Values shorter than 8 bytes are scrubbed in exact form only, so that short strings don't erase ordinary output.

2. **Every channel a run returns is scrubbed by the same function**, before anything leaves the app:
   - stdout and stderr, including the head and tail cut;
   - the error and refusal text;
   - any file content or file preview a run hands back (output files, images' alt text, a rendered table);
   - the result of `skill_run` and of a `run_python` recognised as a skill.

   Logs already carry names only, and a test says so.

3. **This is a safety net, not the guard.** A script that wants to leak a value can always transform it (reverse it, split it, send it over the network). The guard remains the approval card and the network setting. The spec says this plainly, so nobody reads scrubbing as a sandbox.

**Implementation plan.**

- `src-tauri/src/pysandbox/secrets.rs`: one `Scrubber` built once per run from the values. It precomputes every form, matches by longest form first, and keeps the head and tail cut handling. `scrub_stream` and every other output path use it. The table of forms is the test vectors.
- Find every channel a run's result leaves the app by (`app_run.rs`, `run.rs` reports, `features/skills/rust/ipc.rs` `execute`, the Python feature's `ipc.rs`), and route each through the scrubber.
- Tests: a sentinel value printed in each form, in stdout, in stderr, in an error, in a returned file, and across the cut, never appears in the result. A short value is not over-scrubbed.
- Spec: `SPECs/agent-python-sandbox-spec.md` "Holding secrets": the forms, the channels, and "a safety net, not a sandbox".

**Verification.**

- [ ] Every form in the table is replaced, in every channel.
- [ ] Values shorter than 8 bytes are replaced in exact form only.
- [ ] The cut handling still works.
- [ ] No value reaches a log, an event or a note (sentinel).

## Addendum (2026-12-03, decided with the maintainer): one request card can ask for several secrets

**Trigger.** A chat needed two keys from the same Datadog org. The agent asked for them one call at a time. The user stored one, the agent asked again for the other, and the user had to say "Ask for it". The maintainer: "We should make that the agent can ask to create multiple secret in one go."

**Decision.**

1. **`ask_user_for_secret` takes a list.**
   - `secrets` is a list of `{name, reason}`, at most 5 items. The names follow the same rules as today and appear at most once each.
   - The one-secret form, `name` plus `reason`, keeps working as a list of one, so existing skills and the shell form keep working.
   - The shell form is `writer ask_user_for_secret secrets=-` with a JSON heredoc. Both forms come from the registry, and the single form stays in the route note.
2. **One card, one row per secret.**
   - Each row shows the name, its reason in plain text with the destination host in bold, a status ("Not stored", "Stored"), and **Save…**, which opens Writer's own entry window, as today.
   - The rows reuse the per-secret row the skill card already uses ("Secrets this skill declares"). There is one row component, not a second one.
   - **Not now** declines the whole card, and **Mute** works as today.
   - The card closes when every row is stored or the user dismisses it.
3. **The limits count cards, not names.**
   - A card of several secrets takes one slot of the per-turn limit (3) and one of the per-chat limit (10), as one card does today.
   - Five names per card keeps one card from becoming a flood.
   - Muting stops every pending row.
4. **The agent is told once, when the card closes, through the one `CardNote` path.**
   - The note names the secrets that were stored and the ones that weren't: "The user added `DD_API_KEY_PBSC`, `DD_APP_KEY_PBSC`." / "The user added `A`; `B` was not added."
   - Nothing is sent while rows are still open, so the agent waits for the whole set instead of asking again.
5. **Guidance.** The `ask_user_for_secret` description and the `writer-python` / `writer-skills` skills say: ask for every secret a task needs in one call, for example an API key and an app key from the same service.

**Non-goals.**

- A form that takes values in the chat: values are only ever typed in Writer's entry window.
- Raising the per-chat limit.

**Implementation plan.**

- The command's spec in the registry, `cli/registry.rs` with the agent-only tool `ask_user_for_secret`: a `secrets` JSON parameter (verbatim, stdin), with `name` and `reason` kept as the one-item form. Validation is shared, through one parser.
- `src-tauri/src/agent/runner.rs`: `secret_open` holds a list of rows. One `take_secret_prompt` call is made per card. The close and the note go through `card_note.rs`. `drop_open_cards` resolves every row.
- `agent/events.rs` and `features/agent/web/lib/events.ts`: the event carries the rows.
- `features/agent/web/components/secret-card.tsx`: rows, built from the shared row component of `features/skills/web/components/skill-cards.tsx`, moved to a core place both can import.
- The bundled skills' text; bump `BUNDLE_VERSION`. Specs: `SPECs/agent-python-sandbox-spec.md` "Holding secrets".

**Verification.**

- [ ] One call with two names shows one card with two rows. Storing both sends one note naming both. Storing one and dismissing sends a note naming each one.
- [ ] The one-name form still works, on the MCP and shell routes.
- [ ] A card with several names takes one slot of each limit. Six names are refused with a clear message.
- [ ] Duplicate or invalid names are refused before any card shows.
- [ ] Mute and Not now close every row.
- [ ] A value never appears in an event, note or log (sentinel test).

## Addendum (2026-12-04): approval hardening after the D8 reviews

Four loose ends of the card wait (D8) closed in one change; none changes who may run what.

- **Values after the approval.** `AppApprover::approve` checks only the grants before Writer's card (`app_run::check_granted`, which copies no value), so a name that can never be used still gets no card. The values and the read-time rules (`app_run::values`) come after the approval is granted: a denied or waiting run never reads a value. The grants live in the same Keychain document as the values, so the first grant check of a session may load that document; what this removes is the value read and the value copies before a decision.
- **A caller that ends after approving.** `run_online` and the skill route's `run_checked` hold a `LateRun` guard from the approval to the answer. A call dropped in between (the blocking run cannot be stopped) tells the chat once, with its next message, that the output was lost.
- **One request, one slot.** A secret request asked again while its card is open (same names, reasons and hints), by a repeat or by two parallel calls, joins that card and takes no slot of the per-turn and per-chat limits.
- **A missing skill's "Always allow"** is listed in Settings > Agent > Skills as Missing, with Revoke, instead of staying hidden in the keychain.

Smaller: `ask_user_for_secret`'s two shell forms are parameter-name groups rendered from the declared parameters (a contract test checks each name), and the answer text of a chat that ended is `ipc::CHAT_ENDED_TEXT`, apart from the `agent.chat-ended` point.
