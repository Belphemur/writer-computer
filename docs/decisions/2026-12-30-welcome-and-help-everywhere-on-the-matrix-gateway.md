---
status: accepted
date: 2026-12-30
decision-makers: Writer maintainers
---

# Welcome a paired user with the commands, and answer help everywhere, on the Matrix gateway

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.2, §6.3, §6.4, §6.5, §9.2 (phase 13). Amends, and does not replace, [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md).

## Context and Problem Statement

A person who pairs their phone with the bot meets three gaps (issue #125). The desktop shows `!pair <code>` as text to select by hand. After the code the bot says "Paired." and nothing about what it can do. And `!help` does not list the commands in every room. How does a new user learn the commands without the bot telling anything to people it must not answer?

What happened before this change, checked by running the engine on its fake transport:

| Case                                                                | Before                                                                                                                                                                                 |
| ------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| (a) `!help` from a paired, verified user in a room bound to nothing | Not silence, as the issue says: the first message of any kind got "This room is no longer linked to a chat. …" once per room and process, and every later one nothing. Never the list. |
| (a) the same user opens a new direct chat with the bot              | It becomes their control room, the bot leaves the old one, and `!help` gets the list.                                                                                                  |
| (b) a user before pairing                                           | Not on the allowlist, so not answered. Pairing or the desktop's allowlist puts them there.                                                                                             |
| (c) `!help` in the room of an archived chat                         | The bot has left the room, so the message does not reach it. (Handed one anyway, the engine did what (a) says.)                                                                        |
| (d) `!help` in the pairing room, before the code                    | No answer.                                                                                                                                                                             |

## Decision Drivers

- The bot never lists its commands to, or answers, anyone who is not allowlisted and verified.
- No note text, vault name, path or chat title leaves the host in a text nobody asked for.
- One list of commands in the code.
- Autonomy: help adds no step and no question.

## Considered Options

1. A welcome with the list after a direct pairing, and `!help` answered in every room for a user the bot answers (chosen).
2. A welcome on the first `!new`.
3. Only a line "Send !help" after "Paired.".
4. `!help` in unbound rooms with only a pointer to the control room, no list.
5. Every message in an unbound room answered with the list.

## Decision Outcome

Chosen option: 1, because the user reads the commands at the moment they need them, and can ask again from wherever they are.

Everything in this table was **decided in auto mode, review**: the maintainer was away. It has a "Review:" line in [`TODOS.md`](../../TODOS.md), Up Next.

| Decision                                                                                                                                                                                                                                 |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The desktop's copy button copies the whole line `!pair <code>`, not the code alone. It is an icon with a check for a moment, the same button code blocks have.                                                                           |
| The bot sends the welcome once for each successful pairing in a direct chat, as a second message after "Paired.". Pairing again is a pairing and gets it again.                                                                          |
| The welcome is one fixed line and the control room's list: "Welcome to Writer. Commands work once your device is verified." The device that has just paired is not verified yet, and until it is the bot ignores every command it lists. |
| A group pairing room gets no welcome: the bot leaves it, and its other members are not paired. A control room made without a pairing gets none either.                                                                                   |
| `!help` (also `/help` and `//help`) in a room bound to no chat and no control room gets the control room's list and one line that says where the commands work. When the user has no control room, the line also says how to get one.    |
| Only `!help` is answered there each time. Plain text and other commands keep the one line per room.                                                                                                                                      |
| The pairing room stays silent for everything but the code, also `!help`, and a group pairing room stays silent for `!help` until the bot is out of it.                                                                                   |

### Consequences

- Good, because the pairing command is one click, and the phone shows what to do next without the desktop.
- Good, because the welcome, the control room and an unbound room cannot list different commands: one function has the list.
- Bad, because in an unbound room with other people in it, a paired user's `!help` shows them the list. It holds nothing about the user, and the paired user asked for it.
- Bad, because a host that stops between the pairing and the message sends neither "Paired." nor the welcome later. `!help` gives the same list. (Read from the code: the queue of messages is in memory only.)

## Implementation Plan

- **Affected paths**: `apps/desktop/features/gateway/rust/core/commands.rs` (`help_text`, `welcome_text`, `unbound_help_text`), `apps/desktop/features/gateway/rust/core/engine.rs` (`finish_setting_ok`, `tell_unbound`), `apps/desktop/features/server/web/components/gateway-step.tsx`, `apps/desktop/src/components/copy-button.tsx`, `apps/desktop/src/lib/code-copy-button.ts`.
- **Dependencies**: none.
- **Patterns to follow**: a text to a user goes through `queue_for` with that user as its reader; a new command is one line in `help_text`.
- **Patterns to avoid**: a second command list; a vault name, path, title or message text in any of these texts; a second "copied" state in React.

### Verification

- [x] "Paired." and then the welcome in a direct pairing, "Paired." alone in a group (`features/gateway/rust/core/tests.rs`, one helper `paired_and_welcome` holds the expected text).
- [x] `!help` in the control room, a chat room and an unbound room, with all three prefixes; silence for an unlisted or unverified sender and in a pairing room (same file).
- [x] The button copies exactly `!pair <code>` and shows a check (`features/server/tests/server-feature.test.tsx`).
- [ ] A real phone pairs, reads the welcome and asks for `!help` in an old room. Only a real homeserver shows it: check before a release.

## Pros and Cons of the Options

### 1. Welcome after a direct pairing, help in every room (chosen)

- Good, because nothing has to be known beforehand.
- Bad, because one more message arrives before the user verified the bot.

### 2. Welcome on the first `!new`

- Good, because the commands work by then.
- Bad, because the user has to know `!new` to be told about it.

### 3. Only "Send !help" after "Paired."

- Good, because it is short.
- Bad, because `!help` is ignored until the device is verified, so the first thing the user tries gets no answer.

### 4. A pointer without the list

- Good, because the list is shown only where it works.
- Bad, because a user who lost their control room still does not learn the commands.

### 5. The list for every message in an unbound room

- Good, because no command has to be known.
- Bad, because the bot would answer every line of a conversation that is not for it.

Also rejected: copying only the code, because the phone has to send the whole command; and naming the server's vault in the welcome, because a vault's name can be private and the user did not ask.

## More Information

- Not changed: who is answered, the pairing room's rules and the verification.
- Known, older than this change and read from the code, not tested: a message that arrives while the bot's join of a new control room is being tried again is dropped, `!help` too. The user sends it again.
- Revisit when a second gateway adapter exists: the texts are in the core and name nothing of Matrix.
