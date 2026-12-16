---
status: accepted
date: 2026-12-16
decision-makers: Writer maintainers
---

# Bound Claude chat processes per window by the existing setting, and end idle ones to make room

Refines the process lifecycle of the native agent pane ([`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md), "Process lifecycle" and section 8.1) and the `Transport` seam of [Add OpenCode as an agent backend](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md).

## Context and Problem Statement

A Claude chat tab owns one long-lived `claude` process. A window may hold a bounded number of them. On 2026-12-16 the maintainer sent a first message in a new chat tab and got, twice:

> 4 agent processes are already running in this window: close a chat tab first

No other chat was doing anything. What was found on the machine and in the code:

- Four `claude` processes were alive under the app, all idle, each holding roughly 280 to 360 MB.
- The limit is the constant `MAX_LIVE_PER_WINDOW = 4` (`agent/runner.rs`). `launch` refuses a spawn with `SpawnError::Busy` when the window already has that many live processes, whatever they are doing.
- The setting `agent.max-concurrent-chats` ("Chats running at once", 1 to 8, default 4) is declared in the agent feature's schema and shown in Settings > Agent, and its description promises "Extra chats wait until one finishes". No Rust code reads it. It is a second, dead source for the same number.
- An idle process is ended only by the reaper, after 30 minutes without activity (`Timing::idle_after`, `Session::reap_if_idle`).
- A config change restarts every idle process ("config changed, restarting the idle process"), and `launch` sets `last_activity` to now. The app log shows three chats restarted at once, twice within ten seconds. So an idle chat whose config keeps changing is never reaped, and it holds its slot.
- The limit sits in the shared runner, in front of every transport. An OpenCode chat has no process of its own: one `opencode serve` serves a window and vault.

The maintainer, 2026-12-16:

> "Why is 4 the limit ? For memory reason ? couldnt that be a setting too ?"
>
> "Also error message should be more clear with path forward"
>
> "Also that settings only applies to Claude, not to OpenCode"
>
> "make /adr-skill and clarify the process there too"

Nothing wrote down what the limit is for, what counts toward it, or what happens to a chat whose process is ended or restarted. This ADR does.

## Decision Drivers

- DRY > SOLID > KISS (`.agents/skills/engineering-philosophy/SKILL.md`): one source for the limit, one definition of "idle".
- Quiet interfaces (`docs/soul.md`): a person is not told to manage processes while Writer can make room itself.
- Fail explicitly: when Writer cannot make room, the message says why and what to do.
- Shared agent code names no backend (`agent/boundary_tests.rs`).
- Memory: a `claude` process holds about 300 MB while idle.

## Considered Options

- **A (chosen):** the limit comes from the existing setting; it counts only chats that hold their own process; at the limit Writer ends the least recently active idle process to make room; a config restart of an idle process is not activity.
- **B:** keep the constant and only raise it. Rejected: the dead setting stays, and idle chats still block a new one at any number.
- **C:** no limit, rely on the idle reaper. Rejected: a window with many tabs, or a bug that spawns in a loop, takes memory without bound.
- **D:** queue the chat over the limit until a process ends (what the setting's description says today). Rejected for now: a queued first message with no visible progress is worse than making room at once, and with A a wait only happens when every chat at the limit is in use, where an explicit message with Retry is clearer. Recorded as a possible later step.
- **E:** end an idle process as soon as its turn ends (no long-lived process). Rejected: every message would pay a process start and a `--resume`.

## Decision Outcome

Chosen: **A**.

1. **What the limit is for.** It bounds memory and runaway spawns: at most N chat processes are alive per window. It is not a limit on open chat tabs, and it is not a limit on chats that exist.
2. **One source.** N is the setting `agent.max-concurrent-chats` (global, integer, 1 to 8, default 4, label "Chats running at once"). The runner reads it when it checks a spawn, clamped to the schema's range. The constant `MAX_LIVE_PER_WINDOW` goes. A change applies to the next spawn; lowering it ends no process by itself.
3. **What counts.** Only a chat whose transport holds its own process counts toward N and can be refused by it. The backend's descriptor or its `Transport` states that fact; shared code asks it and names no backend. Today that is Claude. An OpenCode chat never counts, is never refused by the limit and is never ended to make room. Helper calls (`claude --version`, the title call) do not count, as before.
4. **Idle, defined once.** A process is idle when it is live and ready, is not closing, has no turn, no background work, no pending card or request and no queued message. The reaper and the limit use the same predicate.
5. **Making room.** When a spawn finds the window at N, Writer ends the idle process whose last activity is oldest, exactly as the reaper does (same closing reason, same quiet exit), and then spawns. A process that is closing does not hold a slot against the new spawn longer than its exit takes; the count and the claim stay one step under the existing gate, and no lock is held while waiting for an exit. A chat that is in use is never ended for this.
6. **When there is no room.** Only when all N are in use does the spawn fail. The message says so and gives the way out, in the person's terms: the chats are in use in this window, stop one or wait, or raise "Chats running at once" in Settings > Agent. Retry stays. It never says "agent processes" and never tells the person to close tabs that Writer could have freed itself.
7. **What ending or restarting a process means for a chat.** Nothing is lost and nothing is shown:
   - **Idle end** (30 minutes without activity, or to make room): the chat tab stays as it is. Its next message starts a process with `--resume` on the same session. No line is added to the chat.
   - **Config restart** (a setting, skill or rule the process reads changed): an idle process is replaced at once so the next message meets the new config; a busy one is replaced after its turn. This is not activity: `last_activity` is kept across it, so the 30 minutes run from the person's last use, not from the restart.
   - **Reload session** (the person asked): as section 8.1 of the spec.
   - **Tab close, window close, vault switch, feature off, app exit:** the process is killed, as before.
8. **Activity** is what the person or the agent does in the chat: a message sent, a turn running, a card answered, background work. Writer's own housekeeping (a restart, a probe) is not.

### Non-goals

- A queue for chats over the limit (option D).
- A limit across windows, or a memory-based limit.
- Changing the 30 minutes, or making it a setting.
- Any change to OpenCode's server lifecycle.

### Consequences

- Good: a new chat works while other chats are merely open; the Settings control does what it says; idle chats expire on time again.
- Good: the reason for the limit and the life of a chat's process are written in one place.
- Bad: a chat ended to make room pays a process start and a resume on its next message (as after 30 minutes today).
- Bad: with N raised to 8, eight busy chats can hold about 2.4 GB. The person chose it.
- Neutral: the setting's description changes, since "Extra chats wait until one finishes" was never true.

## Implementation Plan

- **Affected paths:**
  - `apps/desktop/src-tauri/src/agent/runner.rs`: `launch` (the limit check under `shared.gate`), `reap_if_idle`, the idle predicate, `last_activity` on a restart, the `SpawnError::Busy` text; remove `MAX_LIVE_PER_WINDOW`.
  - `apps/desktop/src-tauri/src/agent/session.rs`: `Shared::live_in_window` (count only chats that hold a process), the limit read from the settings the session already receives.
  - `apps/desktop/src-tauri/src/agent/backend.rs` or `transport.rs`: the neutral fact "this chat holds its own process".
  - `apps/desktop/features/agent/settings.schema.json` and `features/agent/web/agent-section.tsx`: the description of `agent.max-concurrent-chats`, true to this ADR, terse.
  - `apps/desktop/features/opencode/`: only what answers the neutral fact.
  - `SPECs/native-agent-spec.md` "Process lifecycle": the limit, what counts, making room, what a restart or an idle end means.
- **Patterns to follow:** one predicate for idle; the reaper's closing path for an idle end; settings read through the existing path, never a second default; the adapter and transport traits for backend facts; terse UI text (`docs/design.md`).
- **Patterns to avoid:** a second setting or constant for the limit; naming Claude or OpenCode in shared code; ending a chat with a turn, an open card or a queued message; holding the gate or the session lock across a wait for a process exit; a silent fallback when the setting cannot be read (use the schema default and log it).
- **Tests** (`agent/runner_tests.rs`, the fake `claude` harness; each fails without the change):
  - a chat's first message in a window with N idle live chats spawns, the least recently active one is ended as idle and resumes on its next message;
  - with N chats in use the next one gets the error and none is ended;
  - a chat with an open card or a queued message is not chosen;
  - an idle config restart does not move the idle deadline;
  - the limit follows the setting (2 refuses a third chat in use, 6 allows a fifth), out-of-range values clamp;
  - a transport without its own process neither counts nor is refused, and N of them do not block a chat that has one;
  - the settings schema test and the feature contract tests stay in step.

## Verification

- [ ] `MAX_LIVE_PER_WINDOW` no longer exists; the only source of the limit is `agent.max-concurrent-chats`, read at spawn time.
- [ ] With four idle Claude chats in a window, a fifth chat's first message starts a turn and no error shows; the oldest idle chat's process is gone and that chat answers its next message.
- [ ] With every chat at the limit in use, the fifth shows the new message with Retry, and no process was ended.
- [ ] After a config change restarts an idle process, the reaper still ends it 30 minutes after the person's last use.
- [ ] An OpenCode chat is neither counted nor refused, with the window at the limit.
- [ ] Shared agent code names no backend (`boundary_tests.rs` passes).
- [ ] The setting's description and `SPECs/native-agent-spec.md` say what this ADR says.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `vp check`, `vp test run`, `node scripts/check-adr.cjs --dir docs/decisions` pass.
- [ ] Real window: open five Claude chats, use four, send in the fifth.

## More Information

- **Addendum, 2026-12-16 (from the review of the implementation).**
  - **The app-wide cap.** The agent's one process manager also holds at most 8 chat processes across all windows (`plugin_proc::MAX_PROCS`), which is why the setting stops at 8. That cap follows rule 5 and 6 too: when it refuses a start that carries a message, Writer ends the least recently active idle chat in any window, waits for its exit and tries once more; only when none is idle does the person read that the chats are in use across Writer's windows. A limit across windows as a setting stays a non-goal.
  - **Activity, made exact (rule 8).** A process's output counts as activity only while the chat is in use (a turn, background work, a pending card or request, a line not yet echoed) or when the line carries events for the chat. A new process's handshake with Writer does not.
  - **A restart with nothing to send never ends another chat.** With no place free it stays down quietly, and the chat's next message starts it. Two exceptions: a reload the person asked for says why in a lasting notice (no error, no Retry, which would send the last message again), and a message sent while such a restart is being refused starts the process for that message.
  - **Waiting for a place.** The start waits on the ended process's own exit (its generation), not on a flag, and also waits, with the same bound, when no chat is idle but one is closing.

- Why one user action restarted every idle chat twice within ten seconds on 2026-12-16 is being traced with the fix; the result is recorded in `TODOS.md` or in a dated note here.
- Revisit if a chat ended to make room turns out to resume slowly enough to be noticed, or if people ask for the queue of option D.
