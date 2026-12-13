---
status: accepted
date: 2026-12-13
decision-makers: Writer maintainers
---

# Remember a whole-vault online skill for the project until its files change

This ADR supersedes in part:

- [Let scripts change the whole vault through copy-on-write](2026-12-11-let-scripts-change-the-whole-vault-through-copy-on-write-without-approval.md), point 6, the skill sentence of "No project-wide approval for a run that can send the vault out" ("a skill that reads the whole vault and uses the network is allowed once or for the chat, never for the project"). The run_python half of that bullet stays: no project-wide Always allow covers an online or secret ad-hoc run, and a generic Python online allowance still does not cover a vault-row run.
- [Ask less often on skill cards](2026-12-13-ask-less-often-on-skill-cards.md), the chat_only omission from the split button's dropdown (and RunCard.chat_only itself).

Everything else in both stays: the whole-vault row is part of the approval key, an older trust of a skill's files never covers a vault-row run, the heading of such a run names the whole vault, and the native dialog confirms remembering.

Specs: [agent-skills](../../SPECs/agent-skills-spec.md) "A remembered approval" and the whole-vault paragraph under "Running a skill's script".

## Context and Problem Statement

The maintainer, 2026-12-13, on a whole-vault online skill (authentik-apps: vault row, network, one secret): re-approving asks again on every run in a new chat even though the skill did not change — "we shouldn't have to unless there has been modification to the skill". The log bears the shape out: with the chat allowance offered, runs inside one chat are card-free after the first approval (2026-12-13T06:47:41Z card, then card-free runs), but the allowance is in memory, so an app restart (06:45Z that day) or a new chat asks once more. For this class of skill there was no durable choice at all.

## Decision Drivers

- The remembered approval's real guard is unchanged and already sufficient for guarded skills generally: the skill's content hash (SKILL.md + scripts/), the exact declared secrets, and the exact folders including the whole-vault row, behind a native dialog that names the reach. A files change asks again; arguments and vault files were never part of it.
- The chat_only rule added a second, special remembering regime whose only effect was repetition: the same record, the same dialog, refused storage. Simplicity argues for one rule.
- The risk the 2026-12-11 bullet priced in is real and stated below, not waved away: a remembered vault+online skill can send what it reads out, on any run, until its files change. The maintainer, who owns the vaults and the skills, chose that trade explicitly over a card per chat.

## Considered Options

1. Keep chat_only: durable remembering stays forbidden for vault+network skills (status quo ante).
2. Remember like any guarded skill: the dropdown offers chat and project; standing() consults the keychain record (which must hold the whole-vault row) for such runs too. (Chosen.)
3. Remember for the project only after a second confirmation or a waiting period. Rejected: complexity without a distinct risk it removes; the native dialog already confirms.

## Decision Outcome

Chosen option: **2**.

1. **No chat_only.** RunCard loses the field; standing() always considers the keychain record first-class alongside the chat's allowance; answer_review honours "always" for a vault-row run behind the same native dialog. The dropdown always offers chat and project.
2. **The heading still names the vault.** A run that reads the whole vault and uses the network heads its card with the whole-vault reason (before secrets/folders), so the reach being remembered is the first thing read; the "Reads your whole vault" row stays part of the digest, the ticket, and both remembering records, and an approval given without the row never covers a run with it. An older file-trust still never covers such a run.
3. **run_python is unchanged.** No project-wide Always allow for online or secret ad-hoc runs, and the generic Python online allowance still does not cover a vault-row run. Only a skill's own remembered approval, bound to its files, covers its script.

### Residual risk, said plainly

A remembered whole-vault online skill, once approved for the project, can read the whole vault and send it out on any later run — in any chat, by the agent's shell too — until its files change or the user revokes it in Settings > Agent > Skills. That is the same exposure class as a remembered secret skill, widened to the vault's contents. The maintainer chose it because the alternative was a card per chat for the vaults' normal integration skills, and because editing the skill (the way its reach grows) is exactly what re-asks.

### Consequences

- Good: an unchanged whole-vault online skill asks once, ever (until its files change), like every other guarded skill.
- Good: one remembering rule for guarded skills; RunCard.chat_only and the standing() special case are gone.
- Bad: the exposure above, accepted by the maintainer for their own skills.

## Implementation Plan

- **Decision:** features/skills/rust/trust.rs (RunCard without chat_only), write.rs (standing without the chat_only branch; heading precedence kept), core.rs (no chat_only gate on remembering).
- **Web:** features/skills/web/components/skill-cards.tsx (dropdown always chat + project; one hint), regenerated bindings.
- **Specs:** SPECs/agent-skills-spec.md (remembered approval + whole-vault paragraphs).

## Verification

- [ ] A whole-vault online skill's card heads with the whole-vault reason and offers Allow for this chat and Allow for this project; approving for the project (dialog confirmed) records the row, and later runs in any chat, with any arguments, show no card.
- [ ] After a file of the skill changes, the next run asks again; a record made before the row existed still does not cover a vault-row run.
- [ ] run_python online/secret runs still have no project-wide Always allow.
- [ ] Settings > Agent > Skills lists the remembered vault-row skill with its row badge and Revoke.
