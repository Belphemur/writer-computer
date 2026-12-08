---
status: accepted
date: 2026-12-08
decision-makers: Writer maintainers
---

# Trust a skill with secrets or home folders from its first approved run until its files change

This ADR supersedes in part:

- [Manage vault and project skills…](2026-12-02-manage-vault-and-project-skills-in-a-skills-feature-under-agent.md), its 2026-12-02 addendum point on "Always allow" and the 2026-12-03 addendum "an enabled skill without secrets runs without a card", point 3 (a skill with secrets always asks unless ticked);
- [Grant a home folder to a Python or skill run on a card](2026-12-04-grant-a-home-folder-to-a-python-or-skill-run-on-a-card.md), the rule that a skill with folders "follows the secrets rules" (a card on every run, "Always allow" bound to the run).

It keeps their sandbox, grants and approval texts. Specs: [`SPECs/agent-skills-spec.md`](../../SPECs/agent-skills-spec.md) "Approval, in the app" and [`SPECs/agent-python-sandbox-spec.md`](../../SPECs/agent-python-sandbox-spec.md).

## Context and Problem Statement

A skill that uses secrets (or folders of the home folder) showed a card on every run unless the user ticked "Always allow". That allowance was bound to the hash of the whole run: `SKILL.md`, `scripts/`, the run file and the digest of the vault files the run staged. A run on other files had another hash, so it asked again. A skill whose arguments and files change every run (a Jira report on this week's notes) asked every time, however often the user approved it.

The maintainer, 2026-12-08: approving the first run of an enabled skill trusts it until the skill changes. Later runs need no card, for any arguments and any vault files, until `SKILL.md` or a file under `scripts/` changes.

## Decision Drivers

- A skill is code the user enabled and approved. What can go wrong is the code changing, not the arguments it is given.
- A card on every run teaches a click-through, which is worse for safety than one informed approval.
- One store and one hash: the no-secret trust already binds to the hash of the skill's files, never to git.
- The guards that defeat a plugin in the webview must stay: it can press card buttons, not a native dialog.

## Considered Options

1. Keep the card on every run (status quo).
2. Keep the "Always allow" tick, but drop the staged files from its hash.
3. Make the approval itself the allowance, confirmed in the native dialog; drop the tick.

## Decision Outcome

Chosen option: **3**.

1. **The hash** of a skill's allowance is `skills_run::content_hash` of its manifest: `SKILL.md` and every file of `scripts/` (the run file is one of them), by path and digest. It no longer covers the staged vault files, so `skills_run::skill_hash` is removed. This is the hash the no-secret trust already uses: one hash for every skill. A skill that cannot be hashed whole (a link in `scripts/`, more than 200 files or 4 MB) has none and asks every time.
2. **Approving the card remembers it.** The card of a run of a skill with secrets or folders offers Approve, Allow once and Deny. Approve asks a native dialog that names the skill and what it reaches: `Allow "<name>" to use "JIRA_TOKEN" on every run until it changes?` (folders are named with their mode, the network is named when the skill uses it). Confirmed: the allowance is recorded in the keychain document (`skill_runs`, through `skill_runs_edit`) with its secrets and real folders. Declined: the run is approved once, as "Allowed once" was. Allow once never asks. The approval runs in the same call (the card rules of [writer-cards](../../.agents/skills/writer-cards/SKILL.md)); nothing is asked and then retried.
3. **The card shows every file the approval trusts**, the script first, then the rest of `SKILL.md` and `scripts/`, as a card for a skill without secrets does.
4. **Folders.** What the skill resolves to at run time must still match the recorded real folders and modes (a link re-pointed, a folder allowed sockets since, a wider mode): else a card.
5. **Per-run binding stays.** Each approved card is bound to its own run digest (the ticket), which still holds the arguments, the staged files, the folders and the content hash. A card approved once covers exactly what it showed.

6. **Review hardening (2026-12-08, PR review).**
   - The manifest keys are built from path components and never rewritten: a name that is not UTF-8, holds `\` or `/`, or repeats a key leaves the skill unhashed, so it asks every time.
   - The call that waited on a card (and a late continuation) spends that card's own ticket for the digest recomputed at that moment. An input edited while the card was open gets a new card, never the standing allowance. Independent calls use the allowance.
   - A skill that names secrets or folders is satisfied only by an allowance whose recorded secrets equal its declaration (the folders are held by the folder rule): a plain trust entry never is. The declaration is read from the same `SKILL.md` bytes that were hashed; a listing that disagrees refuses the call.
   - The dialog says the approval holds "with any arguments and any vault files". If the allowance cannot be saved (store full, write failed), the approval completes as a one-time run, the waiting call is told as usual, and the card says it could not be saved.
   - Settings > "Allowed to run" marks an entry whose hash no longer matches the skill's files (an edit, or an entry from before this ADR) "Changed: asks on next run", with Revoke. A new approval replaces the entry (one entry per skill and vault).

### Unchanged

- The shell route never honours an allowance and has no remember: its card offers Approve and Deny only, every time.
- Switching a skill off, deleting or moving it, and revoking or turning off a secret drop or re-key entries as before. Settings > Agent > Skills "Allowed to run" lists them with Revoke.
- A skill that cannot be hashed whole asks every time.
- The no-secret trust (manifest, save in Writer, switch, one-time seed) is untouched. A switch or a save in Writer never trusts a skill with secrets or folders: only an approved card does.
- Network and Online rules.

### Consequences

- Good: a skill the user approved once runs on any arguments and files, with no card, until its code changes.
- Good: one hash for every skill, and one rule: files changed, card.
- Bad: an approval now also covers runs on files the user never saw, since the staged files left the hash. A skill's script is trusted with whatever vault files it is handed, including code it chooses to load from them. The script can read every file the run stages and every folder it was approved with. The guard is the card's list of files, the secrets and folders it names, the native dialog, and the sandbox.
- Bad: a trusted plugin in the webview can press Allow once, as before; it cannot press the dialog, so it cannot create an allowance.
- Migration: an allowance recorded before this change hashed the staged files and will not match. The skill asks once, and the new approval replaces the entry.

## Implementation Plan

- **Hash:** `apps/desktop/src-tauri/src/skills_run.rs`: `content_hash` of the manifest is the one hash; `skill_hash` and `folder_bytes` are gone.
- **Decision:** `apps/desktop/features/skills/rust/trust.rs` (`needs_card` takes no run hash), `write.rs` (the allowance is the content hash; the run card lists every covered file), `core.rs` (`remember_text`, the native dialog's text).
- **Store:** unchanged, `plugin_secrets.rs` `skill_runs` through `skill_runs_edit`. The wire name `always` on `RunCard` / `ReviewAnswer` is kept and means "approval remembered".
- **Web:** `features/skills/web/` `skill-cards.tsx` (Approve, Allow once, Deny; no tick), `skills-section.tsx`, `ipc.ts`, regenerated `bindings.ts`.
- **Specs:** `SPECs/agent-skills-spec.md` §"Approval, in the app"; `SPECs/agent-python-sandbox-spec.md` residual risk (1).
- **Tests:** Rust in `features/skills/rust/` (`write.rs` tests for each verification item), web `skills-ui.test.tsx`.

## Verification

- [ ] A skill with secrets: the first run shows a card; Approve with the dialog confirmed records the allowance; a second run with other arguments and other files shows no card.
- [ ] After `SKILL.md` or a script is edited, the next run shows a card.
- [ ] Dialog declined: the run goes once, the next run shows a card.
- [ ] A skill with folders whose resolved folder changed shows a card.
- [ ] The shell route shows a card on every run and offers no remember.
