---
name: writer-cards
description: How every Writer approval card behaves toward the agent - the call that opens it blocks until the user answers, the answer runs the action in that same call, and the agent never repeats a command to get it run. Use before adding or changing any card or approval (secrets, Python runs, folder grants, skill create/update/run, shell rules, any future tool that asks the user), and when reviewing one.
---

# Writer cards: one call, one answer

A card is Writer asking the user before an agent's action happens. Examples:

- a secret request (`ask_user_for_secret`);
- an online or secret `run_python`;
- folder grants;
- a skill's review on `skill_create`, `skill_update` or `skill_run`;
- a shell command's approval;
- any future tool that needs consent.

This skill is the contract every card keeps toward the agent. It was set by the maintainer on 2026-12-04, and it builds on the D8 addendum of the ADR "deliver Writer's tools as each backend's own plugin with MCP as one route". Apply `.agents/skills/engineering-philosophy/SKILL.md` first. This skill decides behaviour, that one decides structure.

## The rule

1. **The card blocks the agent.** The tool call that opens a card does not return until the user answers. The agent is held on that call and can't end its turn, move on, or call the same thing again "to check". It never gets "approval requested, run it again when approved".
2. **The answer is the result.** When the user answers, the same call returns what happened.
   - **Approved:** Writer does the action and returns its outcome.
     - A run returns its output.
     - A skill create or update returns the written skill (the change is made on approval, not by a second call).
     - A secret request returns that the secret is now stored. The value itself never goes to the agent.
   - **Refused:** the call returns that the user refused, with what they said if anything. The agent is told plainly and must not try the same thing another way. The refusal text says so.
   - **Narrowed:** the user can make it stricter on the card, for example a folder lowered to read-only or a secret left out. The call returns what actually ran, so the agent knows.
3. **One action, never two calls.** The agent must never have to send the command once for approval and once for execution. If a design needs a second call, it is wrong: move the action behind the card's answer.
4. **Every route behaves the same.** MCP, the shell's `writer` command, and OpenCode's plugin tools all go through the same wait and return the same texts. No route is allowed to answer early.

## When the call can't wait any longer

A backend kills a tool call after its own limit: Claude's Bash tool stops at 120 s. So the wait has a ceiling, `ipc::card_wait::CARD_WAIT` (100 s), which a test keeps below `SHELL_TOOL_LIMIT`. When the user hasn't answered by then, the rule still holds in spirit:

- The call answers "still waiting for the user" and tells the agent to wait. It must not retry and must not end the task as done. The card stays, pinned at the bottom of the chat pane until it is answered.
- When the user answers later, Writer does the action anyway, then hands the agent the outcome as a note that continues the chat. The note carries the run's output, the written skill or the refusal. It never says "approved, run it again".
- **A card has no time limit of its own.** It ends with an answer, Stop, the end of its chat or a restart. Stop closes every open card of the chat; a feature with cards of its own drops them on the point `agent.cards-stopped`.
- If the call is gone while an approved run still goes on, the run is stopped with it (its token fires), and a stopped run writes nothing: the token is looked at before the "Keep these changes?" ask and again right before the copy-back. The `LateRun` guard (`ipc::card_wait`) tells the chat once, through `CardNote::RunLost`, so the loss is never silent. It is a fallback to keep rare: the agent must check before running the command again.
- A run that goes on after its call (`finish_later`) is one of the chat's runs in flight (`agent::live_runs`): Stop stops it even when the turn is over, and a chat has at most 4 runs in flight, python and skill runs together. The fifth is refused by name, with no card and no question.
- What the agent hears of a late run is one neutral text (`ipc::late_run_note`, `LateWhy`): it claims no approval, says the true reason the run goes on after the call, and a stopped run says nothing.
- Things that would reload or restart the chat (a config change, an MCP server coming back, a model change) wait while a card is open, and run after the answer.

**The one stated exception: "Keep these changes?"** (ADR 2026-12-12 addendum, point 6). This card asks about what a run already did, before its copy-back, and the run cannot wait past its own call. So when nobody answers in time, the card is taken back (`Reviews::withdraw`) and the data changes are discarded. The result says they were not kept and to ask the user before running it again; the card settles to "Not kept: no answer in time." There is no late action and no note. A run approved with no card that cannot leave the card its floor (`keep::KEEP_FLOOR`, 20 s) takes the late path instead (`finish_later`). No other card may do this.

## Building a card

- **One wait.** Use `ipc/card_wait.rs` (`wait_on_card`, `CARD_WAIT`, `CARD_COMMAND_TIMEOUT`, `LateRun`) and the one answer path, the session's card answer that signals the waiter. Never write a polling loop, a second timeout, or a per-feature wait.
- **One note path.** A late answer goes through `agent::card_note` (`CardNote`) with one text per outcome. Don't write a new "tell the agent" path.
- **Register first, then look.** Register the waiter before reading the card's state, so an answer that lands in between is not lost (see `wait_on_card` in `features/skills/rust/ipc.rs`).
- **Key the approval on what the agent asked.** The ticket carries the user's choices: modes, sockets, secrets left out. The run applies them, and the agent's retry of the same request reuses the ticket instead of opening a second card. A choice can only make the action stricter, never wider.
- **Durable grants.** The choices that outlive one run are:
  - Always allow;
  - For this chat;
  - a writable folder;
  - a saved shell rule.

  Each is confirmed through the native dialog (`ConfirmPort`), because a webview plugin can press a card but can't press the dialog. They're stored in Writer's keychain document, never in a file the agent can write. On a server that holds for the "Always" of every tool (`ApprovalsPort::tool_rules`); on the desktop a tool that is not the shell leaves it to its backend. Whether such a rule answers a request, and whether a card offers Always, is decided in `agent/kept_rules.rs` only: never offer an Always that would not answer the same request again.

  A chat on a server has no dialog there. In its Matrix room the user's reaction is the confirmation (`secret_confirm::AnsweredByUser`, for answers that came from a room or a paired desktop only). The desktop that follows the chat asks in its own native dialog before it sends the answer.

- **Texts are short and say what happens next.** For example "Waiting for your approval in Writer", "Refused by the user: don't retry", "Approved: here is the output". They're the same strings on every route, kept in one place and covered by a test.

## A card in a server's chat

The same card is shown in the chat's Matrix room and on the desktop that follows it, by code that never learns what raised it (`agent/cards.rs`).

- **One registry.** A new kind of card is a row of `CARD_KINDS`: the event that opens it, the one that closes it, what it shows (`CardView`) and how its answer is given. A feature's own card answers the points `agent.card-view` and `agent.card-answer` instead.
- **One answer path.** Every answer from a place goes through `AgentSessions::answer_card`, which claims the card first. The first answer acts, the second hears "Already answered".
- **The view says all of it.** What the user must read to decide is in the blocks, whole, with hidden characters marked; the agent's own words are in `AgentSays`. A secret's value is in none of them.
- **An answer the card does not offer is refused.** A room or a pane shows the offers as they are and adds none.

## Tests every card needs

- An answer given within the wait returns the outcome in the same call: approve, refuse and narrow.
- An answer after the wait reaches the agent as a note carrying the outcome, and the action is done exactly once.
- No route returns before the answer, and the agent's repeat of the same call does not open a second card.
- A chat that ends while waiting releases the call with `CHAT_ENDED_TEXT`.
- On a server: each offer of the card gives its result from the room and from the desktop, and of two answers one acts (`agent/runner_card_tests.rs`).

## Red flags in a review

- A tool description or answer that tells the agent to "call again after approval".
- An action that runs only on a second call.
- A refusal the agent can't tell apart from an error.
- A route-specific wait, a new timeout constant, or a note text written inline.
- A card choice that widens what the agent asked for.
