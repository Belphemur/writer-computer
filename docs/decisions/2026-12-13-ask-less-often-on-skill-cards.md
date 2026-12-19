---
status: accepted
date: 2026-12-13
decision-makers: Writer maintainers
---

# Ask less often on skill cards: allow for this chat on every route, a collapsed run card, and no prompt for an already-granted secret

This ADR supersedes in part:

- [Let a skill with secrets be allowed for a chat or a project on the shell route](2026-12-09-let-a-skill-with-secrets-be-allowed-for-a-chat-or-a-project-on-the-shell-route.md), point 1 (the split button is the shell's; RunCard carries shell) and point 5 (the agent route's Approve remembers, with Allow once beside it). Everything else in it stays: the same record for the chat and the project, the native dialog, the lifecycle, the residual risk.
- [Trust a skill with secrets or home folders from its first approved run until its files change](2026-12-08-trust-a-skill-with-secrets-or-home-folders-from-its-first-approved-run-until-its-files-change.md) is unchanged: the remembered approval is still bound to the skill's content hash, never to the arguments.

Specs: [agent-skills](../../SPECs/agent-skills-spec.md) "Approval, in the app" and "A remembered approval"; [agent-python-sandbox](../../SPECs/agent-python-sandbox-spec.md) "Addendum tools".

## Context and Problem Statement

Measured in the maintainer's log (2026-12-13, OpenCode chat, a whole-vault online skill with a secret):

- Every run of that skill showed a card, whatever the arguments. On the agent route the 2026-12-09 split button was not offered: a whole-vault online run is never remembered for the project (ADR 2026-12-11), so the agent route's card had only Approve, once. The chat allowance that exists for exactly this case was shell-only, so there was no way to say "not again in this chat" (log: approval cards at 05:10, 05:11, 05:13, a 100 s wait expiring at 05:15, a late run at 05:16, another card at 05:17).
- The card showed everything at once: the script and SKILL.md in full, the folder rows and the secret rows filled the chat pane and pushed the buttons down. The maintainer, 2026-12-13: a run's card needs the skill's name and its arguments; the rest can sit behind a spoiler.
- ask_user_for_secret prompted for a secret the project already had (log 05:19): the app marked a row only with whether the name was in the keychain at all (list_ids), never whether the agent may already use it in this chat's project, and opened the card regardless.

## Decision Drivers

- One card shape is one thing to learn and one thing to test; the route a call arrived by no longer changes what remembering is offered (the run digest no longer needs the route either).
- Both remembered choices already go through the same native dialog on every route (2026-12-08, 2026-12-09): ConfirmPort is the guard against a webview plugin pressing a card button, not the route. "A plugin's answer is not heard" was the reason the agent route had no chat allowance; with the dialog confirming, the chat choice is as safe there as the project choice already was.
- The chat allowance is the same record the project allowance holds, checked by the same standing() (content hash, declared secrets, folders and modes): a files change, another secret set, another chat or the chat's end asks again, on any route. Arguments and vault files were never part of it.
- Showing less by default must not hide a choice: the folder read-only picker and a secret's Save move inside the spoiler, reachable in the same card, and the heading still names the secrets and the reach.

## Considered Options

1. Keep the two card shapes (shell split button, agent Approve-remembers) and add a chat dropdown only for the chat_only case on the agent route.
2. One split button on every route: Approve is this run only; the dropdown holds Allow for this chat and (unless the run may send the vault out) Allow for this project.
3. Keep Approve-remembers as the main button on the agent route and add only the chat item to its dropdown.

## Decision Outcome

Chosen option: **2**, plus the collapsed run card and the already-granted short-circuit.

1. **One split button.** A guarded run card (secrets, home folders, or the whole-vault row) on every route: Approve (this run only, the one-shot ticket), dropdown Allow for this chat, and Allow for this project unless the run is chat_only. Deny unchanged. RunCard loses its shell field; for_chat() is "the card offers remembering" (always). The run digest drops the route, so one exact run is one review however it arrived. A skill with no secrets or folders is unchanged on every route (approving trusts its files until they change).
2. **The run card leads with the name and arguments.** Reads, folder rows (with their picker), the skill's files and the secret rows sit behind a closed Details spoiler (a native details element, one rule for every run card). A write's card is unchanged: its diff is the review, shown where it is. The remember hint above the buttons says what the dropdown choices remember until.
3. **An already-granted secret is answered at once.** In the app's ask handler (python:ask_user_for_secret), names the agent may already use in this chat's project (names_granted_in, the check list_secrets answers with) open no card: if all are granted the call returns success saying so; a mixed call's card asks only for the rest and its answer names both. The row's exists (stored somewhere, grant or replace offered) is unchanged for the rest.
4. **Logging.** A run card now logs when it is shown (skill name, guarded, chat_only; never arguments or values), and an all-granted ask logs the count: the 2026-12-13 log had to reconstruct card answers from ipc durations.

### Residual risk, said plainly

Unchanged from 2026-12-09 for the project allowance and extended to the chat allowance on the agent routes: an agent that has a shell can read its chat key and start an allowed skill with no card, bounded to that skill's script, its declared secrets and folders, while its files hash as approved. On the agent route an OpenCode or Claude chat's own tools can now also reach that state, but only behind the same native dialog the project choice already required. The already-granted answer reveals only that a named secret is granted to the agent in the caller's own project, which list_secrets already answers.

### Consequences

- Good: a chat_only skill (whole vault + network) can be allowed for the chat from an OpenCode or Claude chat; later runs in that chat need no card until the skill's files change or the chat ends, with any arguments.
- Good: one button shape, one digest, one rule to explain; the shell-only branch and RunCard.shell are gone.
- Good: the run card fits the pane; the details are one click away, still in the card that minted the grant.
- Bad: the agent route's main Approve no longer remembers by itself. Remembering takes the dropdown (one more click) and its native dialog, as on the shell since 2026-12-09; approving a guarded run by the main button records nothing, and the next run asks again.
- Bad: a chat allowance made from an agent-route card is honoured by later shell runs in that chat (and the reverse), as a project allowance already was.

## Implementation Plan

- **Decision:** features/skills/rust/trust.rs (RunCard without shell, for_chat() = always), write.rs (digest without the route, the card log, Env.route removed), core.rs (for_chat honoured from any card that offers it, same dialog).
- **Web:** features/skills/web/components/skill-cards.tsx (one split button; a run's details behind a closed spoiler; the hint restated), regenerated bindings.
- **Secrets:** features/python/rust/ipc.rs ask() (already-granted names answered at once, the card asks only for the rest).
- **Specs and skill:** SPECs/agent-skills-spec.md, SPECs/agent-python-sandbox-spec.md, the writer-skills skill text (BUNDLE_VERSION bumped).

## Verification

- [ ] A guarded skill's card on the agent route (OpenCode/Claude) offers Approve, Allow for this chat and Allow for this project; a whole-vault online run's card offers the chat and never the project, on every route.
- [ ] Allow for this chat from an agent-route card: a later run of the same skill in that chat, with other arguments, shows no card; after a file of the skill changes, or in another chat, it asks.
- [ ] A run's card shows the name and arguments first, with reads, folders, files and secrets behind a closed Details spoiler; a write's card shows its diff with no spoiler.
- [ ] ask_user_for_secret for a secret already granted in the chat's project returns at once with no card; a mixed list's card asks only for the rest.
- [ ] The log names a shown run card and an all-granted ask (counts, never values).

## Amendments

- **2026-12-19 — an explicit update request is not short-circuited (issue #79).** Point 3's
  short-circuit applies to ordinary `ask_user_for_secret` requests only. An item marked
  `"update": true` (or the call's `update` flag) for a secret the agent is already granted in
  this chat's project opens the request card with an update row: Replace… only (no Grant), the
  answer says whether it was updated ("The user updated `A`." / "The user did not update `A`."),
  every refused name, added or updated (including a fallback update row handled as an ordinary
  ask and a mixed card with a declined add row), ends with "Don't retry; ask the user what they
  want instead.", and the value is still typed in Writer's entry window and confirmed by the
  native dialog. An update request for a name the agent is not
  granted in this project is handled as an ordinary request (missing → Save…; stored →
  Replace…/Grant), so the user decides whether it is granted; replacing a value goes through the
  same `save_from_card` path and never adds a consumer or widens a grant. The rule "no card for a
  name already granted to the agent" stands for every ordinary ask. Decided in auto mode;
  review.
