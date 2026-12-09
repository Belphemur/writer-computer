---
status: accepted
date: 2026-12-09
decision-makers: Writer maintainers
---

# Let a skill with secrets be allowed for a chat or a project on the shell route

This ADR supersedes in part:

- [Deliver Writer's tools as each backend's own plugin, with MCP as one route](2026-12-02-deliver-writers-tools-as-each-backends-own-plugin-with-mcp-as-one-route.md), D4 point 3 ("a call that reached the app by the shell route and uses secrets always shows its card: no standing approval covers it"), for a skill's script runs only. D7 point 3 already refined it for a chat allowance of `run_python`; this extends the same refinement to a skill's runs and to the project allowance.
- [Trust a skill with secrets or home folders from its first approved run until its files change](2026-12-08-trust-a-skill-with-secrets-or-home-folders-from-its-first-approved-run-until-its-files-change.md), the line under "Unchanged" that says "the shell route never honours an allowance and has no remember" (and the matching verification item).

Everything else in both stays: the hash, the native dialog, the per-run ticket, the folder rule, the sandbox. Specs: [`SPECs/agent-skills-spec.md`](../../SPECs/agent-skills-spec.md) "Approval, in the app" and [`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md).

## Context and Problem Statement

The card for a run of a skill that declares secrets (a vault skill `jira-api` with `JIRA_API_TOKEN`) offered Approve and Deny and nothing to remember when the run came by the agent's shell (`writer skill_run ...` from the agent's Bash tool). That is how D4 and the 2026-12-08 ADR left it: the shell's chat key is readable by every process of the agent's tree, so no standing approval was honoured there.

The maintainer's organization blocks Writer's MCP server in Claude chats, so the shell is their normal route, not a fallback. Every run of an approved skill asks again, which is the click-through the 2026-12-08 ADR set out to remove.

The maintainer, 2026-12-09: on the shell route a guarded skill card (secrets or folders of the home folder) offers a split button like the `run_python` card: Approve (this run only), and in the dropdown Allow for this chat and Allow for this project.

## Decision Drivers

- The shell is a first-class route for this user; a rule that only protects the MCP route leaves them with a card per run.
- The key is readable by the agent's own shell whatever Writer does; refusing the allowance there protects against a process that is not the agent, not against the agent.
- D7 already took this step for a chat allowance of a Python run. A second, different rule for skills is a thing to explain.
- A webview plugin can press card buttons but not a native dialog: every allowance still goes through one.

## Considered Options

1. Keep D4: a card on every shell run (status quo).
2. Honour only a chat allowance on the shell, like D7.
3. Offer both: this chat (memory) and this project (the existing hash-bound keychain allowance), on the shell route.

## Decision Outcome

Chosen option: **3**.

1. **The card.** A skill run card that is guarded (`CardReason::guarded`: secrets or folders) and came by the shell shows a split button. The main action is **Approve**: this run only, the one-shot ticket as before. The dropdown holds **Allow for this chat** and **Allow for this project**. Deny is unchanged. `RunCard` carries `shell`, and `always` is now true on the shell for a guarded skill whose files can be hashed whole. A skill with no secrets or folders is unchanged on every route (approving a card trusts its files).
2. **Allow for this chat.** The same approval record the keychain would hold (the skill's content hash, its declared secrets, the real folders with the modes the user chose), kept in memory by the chat's session beside D7's allowances (`AllowKind::Skill`), never stored. It ends with the chat, a quit, a project change or Stop on its line. It is scoped to that skill: `trust::approves` needs the same content hash and the same declared secrets, so a changed `SKILL.md` or script asks again, and another chat asks. It is shown as the same quiet allowance line, naming the skill, with Stop. It is confirmed in a native dialog, like D7's. The card's answer is the one answer path of the other cards (`skills_review_answer`, `ReviewAnswer.for_chat`): the call that waited runs in the same call.
3. **Allow for this project.** The existing allowance (`run_allow.rs`, keychain document `skill_runs`, one per skill and vault, until `SKILL.md` or a script changes) is recorded from the shell card the same way, behind its native dialog, and is now honoured on every route, the shell's included. "Project" keeps the meaning it has in that ADR: the skill and the vault. The chat's Writer project is not used. Settings > Agent > Skills "Allowed to run" lists and revokes it as before.
4. **What the card and the dialogs say.** One sentence per scope, in `shared/skill-allow-notes.json`, read by the web card (under each dropdown item) and by the native dialogs (appended to their text), so they cannot differ. Chat: "Programs the agent's shell starts in this chat can use it too." Project: "Programs the agent's shell starts can use it until the skill's files change." Neither says "secrets", since a skill may declare folders only. The project dialog says it on every route, because the allowance is honoured on the shell however it was made.
5. **MCP route.** Unchanged: Approve remembers (dialog), Allow once does not. A chat allowance made on a shell card is held by the chat, so a later MCP run of the same skill in that chat is covered too.
6. **Lifecycle.** The chat's allowance goes with the skill: switching the skill off, deleting it or moving it drops it from every chat of every window (`AgentSessions::revoke_skill_allowances`, called beside the keychain entry's revoke, a global skill's across vaults), and its line disappears. Switching it back on asks again.

### Residual risk, said plainly

An agent that has a shell can read the key in its own environment and call `writer skill_run` for an allowed skill without a card. Before this decision that call showed a card; now, for a skill the user allowed for the chat or the project, it does not. What it can run is bounded the same way as on the MCP route: only a skill's own script, with only its own declared secrets and folders, only while the skill's files hash as the user approved, inside the sandbox. It cannot run other code with the secrets, change a skill without a card, or widen the folders. The user chose this because the alternative on their route is a card per run.

### Consequences

- Good: a shell-route skill the user approved runs without a card for the chat or until the skill changes.
- Good: one record and one rule for both routes; the route only changes which choices the card offers.
- Bad: the agent's own shell can start an allowed skill with no card (the residual above); programs it starts can too.
- Bad: a project allowance made from a shell card also covers later MCP runs, as the allowance always did.
- Bad, stated plainly: allowances that already exist in the keychain, confirmed under the 2026-12-08 ADR when the shell route refused them, are now honoured on the shell route too. Their dialog did not say so. They are widened without asking again, at the maintainer's choice; the project dialog says it from now on, and Settings > Agent > Skills "Allowed to run" lists and revokes them as before.

## Implementation Plan

- **Decision:** `features/skills/rust/trust.rs` (`needs_card` has no route; it takes the chat's record; `RunCard { always, shell }`, `approves`), `write.rs` (`standing`, the one place that picks the approving record, the chat's or the keychain's, in `Env::chat_run`; `needs_card` now answers only a skill with no secret or folder), `core.rs` (`ReviewAnswer.for_chat`, the two dialogs, `Answered::chat_grant`), `commands.rs` (hands the grant to the session before the agent is told).
- **Session:** `src-tauri/src/agent/runner.rs` (`AllowKind::Skill`, `allow_skill_for_chat`, `skill_chat_allowance`), `session.rs`, `ChatHandle::skill_chat_allowance` (`ipc/host.rs`, `commands/ipc.rs`), `ChatAllowance.skill` (`agent/events.rs`).
- **Web:** `features/skills/web/components/skill-cards.tsx` (the shared `SplitButton`), `src/lib/secret-copy.ts` (the two notes), `chat-allowance-line.tsx` (the skill name), regenerated bindings.
- **Specs and skill:** `SPECs/agent-skills-spec.md`, `SPECs/agent-python-sandbox-spec.md`, the `writer-skills` skill text.
- **Tests:** Rust in `trust.rs`, `write.rs`, `core.rs` and `agent/runner_tests.rs`; web `skills-shell-route.test.tsx`.

## Verification

- [ ] A guarded skill's shell card offers Approve, Allow for this chat and Allow for this project; an unguarded skill's card is unchanged.
- [ ] Allow for this chat: a later shell run of the same skill shows no card; after `SKILL.md` or a script changes, or in another chat, or after Stop, it asks.
- [ ] Allow for this project: the dialog names the shell; after it, a shell run shows no card until the skill's files change.
- [ ] Switching the skill off, then on, or deleting it, ends its chat allowance and its line; the next run asks.
- [ ] The MCP route still offers Approve (remembers) and Allow once.
