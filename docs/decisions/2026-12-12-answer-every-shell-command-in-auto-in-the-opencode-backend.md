---
status: accepted
date: 2026-12-12
decision-makers: Writer maintainers, the user
---

# Answer every shell command in `auto` in the OpenCode backend

## Context and Problem Statement

[ADR 2026-12-07](2026-12-07-let-auto-mode-approve-everything-but-real-risk-and-make-code-mode-a-proper-path.md) made `auto` approve everything in the OpenCode backend except a list of real-risk cards. Two of those were shell heuristics:

- a **shell call whose command Writer has not seen** (a permission with no readable command input or resource), and
- a command that **reads a process's environment** (`ps -E`, `/proc/*/environ`), because the OpenCode server's password lives in its environment.

The first one kept carding ordinary work in a codemode `execute` script. OpenCode 2.4.5 sends no `metadata.input` for a core tool inside a script, and the permission's `resources` is a list of the line's pieces: `getent hosts tower; ping -c1 -W2 tower | head -20` arrives as several resources, which `shell_call` read as `Unseen` (only one resource was read as a typed command). The source call may also be an inner call the mapper does not link to `execute`, so `Ask.via` can be `None`. In `auto` that meant a permission card per such command, exactly the mode the user did not want to interact with.

The user (2026-12-12): "Even in auto mode for opencode I keep having to approve every single command run by execute tool codemode", then: "Let's go with the idea that auto mode mean everything is accepted for the commands, even what we thought could be non safe."

## Decision

In the OpenCode backend, `auto` answers **every shell request** itself, `once`, for the chat's own session and for a writing role's session:

- direct or an inner call of a codemode `execute` script;
- seen or unseen (no input, no resource, an empty command, several resources);
- whatever the command reads, a process's environment included.

`modes.rs` `auto_card_risk` no longer has a shell branch; a shell request is never a card there. The non-shell real-risk cards stay: an edit not confined to the vault, the question tool, and Writer's destructive/open-world tools and `asks_when` calls. Read-only roles are still denied by their own rules and Plan still denies the shell at the server.

A shell request with a command Writer can read still passes the shell gate first (the transport): what the gate refuses — secrets and keychain tools, pip installs, offline `curl`, an unapplied rewrite — is still refused. The gate is not a permission card, and this decision does not weaken it.

## Consequences

- Good, because an `auto` chat runs ordinary commands, pipelines and codemode scripts without a permission card, including the `getent`/`ping`/`tailscale` line that motivated the change.
- Good, because the rule is simpler: `auto` means shell commands are approved, full stop; no command-text classifier decides whether to ask.
- Bad, because a command that reads the server's process environment (`ps -E -p <server>`, `/proc/<pid>/environ`) now runs in `auto` without a card. The password is in that environment (`SPECs/opencode-backend-spec.md` 10.9, captures `perm-env-ps-probe`), so the model can reach the local server's API through the shell. This is the accepted meaning of `auto`; `manual` remains the mode that cards such commands, and the shell is the user's full account authority anyway.
- Bad, because an unseen command can no longer be refused by Writer for being unseen; only the shell gate's text analysis can refuse it. A codemode script's whole-script `execute.before` gate still applies to literal `tools.shell` commands.
- Neutral: `dontAsk`, `manual`, `acceptEdits` and Plan are unchanged.
- 2026-12-16: the whole-script `execute.before` pre-gate noted above is now rewrite-only ([ADR 2026-12-16](2026-12-16-make-code-modes-shell-pre-gate-rewrite-only-and-redirect-shell-python-at-runtime.md)): it applies deterministic literal `tools.shell` rewrites and never refuses the script; every inner shell call is judged at runtime on the actual command, including a dynamically built Python call rewritten to `writer run_python`.

## Implementation Plan

- **Affected paths**: `apps/desktop/features/opencode/rust/modes.rs` (drop the shell branch of `auto_card_risk`; update the module header, `codemode_call`, `auto_mode`, `auto_allow` docs and the modes tests), `apps/desktop/features/opencode/rust/transport_tests.rs` (an inner codemode shell call is answered in `auto` with one resource, several resources, and a process-environment read; the `settle` marker is a question request so it still cards in `auto`), `SPECs/opencode-backend-spec.md` (A1 amendment 2026-12-12, mode table, 10.9), `CHANGELOG.md`.
- **Dependencies**: none.
- **Patterns to follow**: keep the one policy place (`ModePolicy::auto_allow` and `auto_card_risk`); no new classifier and no new card text.
- **Patterns to avoid**: do not answer non-shell real-risk cards, do not write a session-level allow, do not touch Claude's `auto`.

### Verification

- [x] Rust: `cargo test --lib features::opencode` passes, including the modes tests (an unseen shell, several resources, a process-environment read and an empty resource list are all answered in `auto`; an unconfined edit and the question tool still card) and the transport tests (a codemode inner shell is replied `once`).
- [ ] Real window (maintainer): an `auto` OpenCode chat runs the codemode script that reads Traefik on `tower` without the "getent hosts tower" permission card; a `manual` chat still cards a writing shell command.

## Alternatives Considered

- **Fix only the multi-resource reading** (join or scan `resources` so a pipeline is a known command): rejected with the user, who asked for `auto` to accept every command, not just to classify more of them.
- **Keep the process-environment card while answering unseen commands**: rejected for the same reason; it was the other half of "what we thought could be non safe".
- **Bypass the shell gate too in `auto`**: not chosen. The gate is a pre-run refusal (secrets, Python, offline curl), not an approval card; disabling it would lose protections the user did not ask to drop.

## More Information

- Supersedes the shell-risk exceptions of [ADR 2026-12-07](2026-12-07-let-auto-mode-approve-everything-but-real-risk-and-make-code-mode-a-proper-path.md) point 1 and its "unseen shell" consequence; the rest of that ADR (Code Mode, non-shell risk cards, no session-level allow, Claude unchanged) stands.
- Related: [ADR 2026-11-30](2026-11-30-answer-read-only-shell-commands-and-codemode-calls-in-auto-ourselves-for-opencode.md) (read-only shell, codemode in `auto`) and the shell gate [ADR 2026-12-02](2026-12-02-gate-every-agent-shell-call-through-one-writer-decision-before-it-runs.md).
- Revisit if the OpenCode server password can be kept out of the server's environment (a socket or a 0600 file): then the process-environment read loses its special weight and `auto` needs no shell exception either way.
