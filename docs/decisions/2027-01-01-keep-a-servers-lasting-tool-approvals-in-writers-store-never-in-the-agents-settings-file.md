---
status: accepted
date: 2027-01-01
decision-makers: Writer maintainers
---

# Keep a server's lasting tool approvals in Writer's store, never in the agent's settings file

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §6.7. Follow-up of lane 3 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md), pull request #150.

**Adds to** [show a server chat's cards in its Matrix room](2026-12-31-show-a-server-chats-cards-in-its-matrix-room-and-on-the-desktop-that-follows-it.md), section 4 (lasting answers), and to [gate every agent shell call through one Writer decision](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md), which keeps the lasting answers of shell commands in Writer's store on both backends. Both stand.

All of it was **decided in auto mode, review**. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`.

## Context and Problem Statement

A headless Writer server (`writer serve`) runs agents (Claude Code, OpenCode) on a vault. When an agent asks to use a tool, the user gets a card in a Matrix room or on a paired desktop, and can answer "Always". For a shell command Writer keeps that rule itself, in its secret store. For every other tool the answer went to the backend: Claude Code wrote it into `<project>/.claude/settings.local.json`, OpenCode into its own saved rules.

The agents of a server can write both. An agent could therefore add rules, or hooks, to the file that decides what it may do. Nobody sits in front of a server to see that.

Where does a server keep a lasting yes, and how does a later call hear it?

## Decision Drivers

- An agent must not be able to write what it is allowed to do.
- A remembered approval is never asked for twice, in any mode that can act (the maintainer's rule).
- A rule never allows more than its card said.
- One way for both backends, and one place that decides.
- The desktop does not change: there the user's own Claude Code shares the file, and sees what is in it.

## Considered Options

1. Writer keeps the rules in its own store and answers the calls they cover.
2. Keep the backend's file, and refuse the agent's writes to it.
3. Writer keeps the rules and hands them to Claude Code at each start (`--allowedTools`).
4. Leave it as it is.

## Decision Outcome

Chosen: **1**, with the refusal of option 2 added to it, because a file the agent's own user can write cannot hold the agent's limits, and because it is the only option that works the same for both backends.

1. **Where.** A lasting yes for a tool that is not the shell is saved as the rule its card showed (`WebFetch(domain:example.com)`, or the tool alone), by project, in a list beside the shell rules and within the same limits (`PluginSecrets::tool_rules`). The backend is told to allow this one call and saves nothing. "For this chat" stays the backend's, in memory. Cannot be saved: allowed once, and the card says so.
2. **Who decides.** `ST/agent/kept_rules.rs` alone: whether a kept rule answers a request, and whether a card offers Always. A request is covered when every rule of one of the backend's own suggestions for it is the same as a kept rule, belongs to a tool that is allowed whole, or is below a kept folder. `**` is everything below a folder and `*` one level, but for the actions a backend's tool table lists as `fileActions`: OpenCode writes every folder outside the vault as `/a/*` and means all of it. Anything a backend would match in another way asks again.
3. **What comes before a rule.** A call that names the vault's configuration is never answered by one. A file reached through a link is not, unless the whole tool is allowed. Which tools open files is said by the backend's tool table (`ToolTable::opens_files`; `fileActions` in OpenCode's).
4. **When a rule is heard.** In every mode that can act. Claude Code denies a call in `dontAsk` without a question, so a `PreToolUse` hook on every tool (`KEPT_GATE_CALLBACK`) asks `kept_rules.rs` before the mode decides and answers `allow`. It is registered on a server only.
5. **Plan is the exception.** There a kept rule answers nothing: the user chose a mode in which nothing is changed, and gave the rule for a chat that acts.
6. **What a card offers.** Always is there only if the rule can be kept (its length) and would answer this same request next time. So a linked file's card has none.
7. **Open requests.** An Always also answers the other requests of the chat that wait and that the rule covers.
8. **Claude Code's settings are closed to a server's agents.** `.claude/settings.json` and `.claude/settings.local.json` of any folder join `.obsidian` and `.git` in the one list (`vault_ops::is_unattended_protected`). Writer's own tools are refused **at the write** (`vault_ops::confine`, on a host), on the source and on the destination, whatever their arguments are called; a later tool gets it too. The check is for the whole process of a host, so it also refuses a read through Writer's tools, and the `writer` command of a person in the server's container. What Git syncs from the user's own remote is written as before. For tools that are not Writer's the guard reads the input (`ST/agent/vault_config.rs`), now also the keys a destination has (`to`, `dest`, `destination`, `target`, `output`, `uri`). The shell gate reads the same list.
9. **No migration.** Rules that a server wrote into `settings.local.json`, or OpenCode into its saved rules, before this stay where they are and stay in force. Writer cannot tell which of them a user gave.

### Conflicts, for the maintainer

- **"A remembered approval holds in every mode" and "Plan changes nothing".** Plan won. The other choice: a kept rule answers in Plan too, so a tool that writes could run there with no card.
- **The hook is given no suggestions,** so the rule a call needs is worked out from its input (`ClaudeAdapter::rule_for`): the host for `WebFetch`, the absolute path for `Read` and the edit tools, else the whole tool. A rule written relative to the project (`Read(docs/**)`) and one for a single skill (`Skill(name)`) are not recognised there. The call then follows its mode: it is asked about, and the kept rule answers that; in `dontAsk` it is refused.

### Non-goals

- The desktop: its backends keep these rules as before.
- A list of a server's kept rules with Remove. In `TODOS.md`.
- Making the shell a boundary. The gate reads text. What confines a server's agents is [their sandbox](2026-12-31-confine-a-servers-agents-so-they-cannot-reach-the-secret-store-or-the-protected-folders.md).

### Consequences

- Good, because an agent cannot give itself a tool by editing a file through a file tool or one of Writer's tools.
- Good, because both backends save, match and refuse in one place.
- Bad, because Writer matches by the words of a rule. Where the backend would have seen a match, the user may be asked again. It never allows more.
- Bad, because on a server every Claude tool call now makes one more round trip to Writer. It reads a list in memory.
- Bad, because a shell line in auto mode can still reach the files when it does not name them: `cd .claude` first, a folder linked or renamed to `.claude`, the name as a pattern or from a variable, or Writer's own command with `WRITER_HOST` unset. Accepted for now; in `TODOS.md`.
- Bad, because hooks and `allowed-tools` in the front matter of a skill, command or agent under `.claude/` are another way to the same end, which this does not close. In `TODOS.md`.
- Neutral: the list is by project, not by backend. No rule of one answers the other, because their tools have different names.

## Implementation Plan

- **Affected paths:** `ST/agent/kept_rules.rs` (new), `permission_update.rs`, `runner.rs`, `cards.rs`, `ports.rs`, `transport.rs`, `stdio_transport.rs`, `claude_stream.rs`, `claude_adapter.rs`, `tool_table.rs`, `vault_config.rs`; `ST/vault_ops.rs`; `ST/plugin_secrets.rs`; `ST/secret_confirm.rs`; `F/agent/rust/host_ports.rs`; `F/gateway/rust/core/policy.rs`; `F/opencode/rust/modes.rs`, `config.rs`, `F/opencode/tools.json`; `apps/desktop/shared/shell-gate-vectors.json`.
- **Dependencies:** none.
- **Patterns to follow:** `ApprovalsPort::tool_rules` returns `None` where the backend keeps the rules; ask that, never "is this a server". A new check of a request goes into `KeptRules::covered_by`. A new protected file goes into `is_unattended_protected`.
- **Patterns to avoid:** a guard by argument name for one of Writer's own tools; a backend's tool name in shared code; `updatedPermissions` on a server.
- **Configuration:** none. **Migration:** none (section 9).

### Verification

- [x] Writer's tools write neither file on a server, by `to`, by `to` and `name`, by `append` or by `prepend`, and do on a desktop: `cli::tests::on_a_server_no_tool_writes_claudes_settings`.
- [x] The list holds for every spelling, `.` and `..` included, and through links: `vault_ops::tests::an_unattended_chat_does_not_write_claudes_settings`, and the rows of `shell-gate-vectors.json`.
- [x] No kept rule answers a call on the vault's configuration, `mcp__writer__move` included: `on_a_server_no_rule_answers_a_call_on_the_vaults_configuration`.
- [x] A rule covers what its card said and no more: `kept_rules::tests`.
- [x] The hook answers in `dontAsk` and auto, and not in Plan: `on_a_server_the_hook_hears_a_kept_rule_in_every_mode_but_plan`, `on_a_server_no_kept_rule_answers_in_plan`.
- [x] A rule too long to keep is not offered, and a linked file has no Always: `on_a_server_a_rule_too_long_to_keep_is_not_offered`, `on_a_server_a_folders_rule_does_not_follow_a_link_out_of_it`.
- [x] One Always answers the open requests it covers: `on_a_server_an_always_answers_the_requests_already_open_that_it_covers`.
- [x] OpenCode: Always sends `once`, is saved, and the next request has no card; a link in a kept folder asks, also from a script: `an_always_is_kept_by_the_server_and_answers_the_next_request`.
- [ ] With the real Claude Code: the hook's empty answer leaves a call to its mode, as Writer's other hooks rely on already; its `allow` runs a built-in tool in `dontAsk`, and its suggestion for a second request reads like the first. Recorded shapes only so far. If either differs, the user is asked or the call is refused; nothing more is allowed.
- [ ] With the real OpenCode, and in a real room: one Always, and no second card.

## Pros and Cons of the Options

### 1. Writer's own store

- Good, because the store is closed to the agents by their confinement, and the shell's rules are there already.
- Good, because OpenCode gets the same without a feature of its own.
- Bad, because Writer has to match rules, and has to be asked before Claude's mode decides.

### 2. The backend's file, with the agent's writes refused

- Good, because Claude Code matches its own rules its own way, in every mode.
- Bad, because the file must stay writable for Claude Code itself, which runs as the agent's user. The refusal would be by tool and by text, and one missed way opens everything.
- Bad, because OpenCode's saved rules would need a second answer.

### 3. Rules handed over with `--allowedTools`

- Good, because Claude Code matches them, in `dontAsk` too.
- Bad, because a rule given in a chat would count only from the next start of its process.
- Bad, because OpenCode has no such argument.

### 4. Leave it

- Good, because nothing is built.
- Bad, because an unattended agent can allow itself any tool, and give Claude Code a hook that runs a program.

## More Information

- Found in the review of phase 15 lane 3. The blind review of #150 found the writes through `move`, `append` and `prepend`, and the two mode conflicts.
- Revisit when a server's kept rules can be listed and removed, when Claude Code can read its rules from a place the agent cannot write, or if the real CLI turns out to ignore a hook's `allow` for a built-in tool.
