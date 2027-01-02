---
status: accepted
date: 2026-12-30
decision-makers: Writer maintainers
---

# Show every approval card in the Matrix room, with its reactions already on it

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §6.5, §6.6, §6.7, §6.8, §6.10. Amends, and does not replace, [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) (its reaction ruling of 2026-12-25 and its approvals section) and [make the host feature plan complete](2026-12-30-make-the-host-feature-plan-complete-opencode-agent-skills-git-and-the-data-features-on-a-server.md) (it implements addendum 3, item 2, and replaces addendum 1, item 3). Keeps the card contract of [`.agents/skills/writer-cards/SKILL.md`](../../.agents/skills/writer-cards/SKILL.md), with one stated change for a server (decision 6).

**What the maintainer decided (2026-12-30):**

- "Let's focus on UX for those, it's okay the gateway gets the same access to data as would the desktop client."
- On the calls that were refused from Matrix (skill create and update reviews, secret-using or online Python runs): "We need that to be build with reactions for the gateway."
- "We need to have the reaction already shown on the card, so the user don't need to go find them but just add to the existing ones."

How it is built (decisions 1 to 10) was **decided in auto mode, review**. Conflicts between ease of use and security follow the rule of 2026-12-30 in `writer-decisions`: take the better experience, write the conflict down. They are in [Security conflicts](#security-conflicts-recorded).

Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`, `G/` is `F/gateway/rust/`. Line numbers are of the branch `feat/phase-12-host-parity` on 2026-12-30; the symbol is the reference. Lane C of phase 12 (agent, skills and Python on a host) was not merged then: what comes from it is named by symbol only, and the plan is written against its layout.

## Context and Problem Statement

A Writer server runs agent chats, and the user talks to them from a Matrix room through the bot of the `gateway` feature. On the desktop, an action that needs the user's consent opens a card in the chat pane. The agent's call waits on that card, and the answer is the call's result. How does the user answer the same cards from a phone, without knowing which emoji to look for?

What the gateway does today:

| Fact                                                                                                                                                                                                 | Where                                                                                                       |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| Three agent events become something in the room: a permission request, a question, a request for secrets. A run approval (`SecretRunRequest`) and a waiting skill review (`CardWaiting`) are dropped | `notification_from_event`, `G/core/agent.rs:109`                                                            |
| Permission cards are answered by `✅` or `❌`; questions by typed numbers (`1`, or `1a 2b` for several questions); a request for secrets is a line of text with no answer but `!stop`                | `policy::approval_reaction` (`G/core/policy.rs:35`), `render::question_card`, `render::secret_request_text` |
| The bot puts no reaction on a card. The card says "React ✅ to allow once, ❌ to deny." and the user has to find the emoji                                                                           | `render::approval_card` (`G/core/render.rs:322`)                                                            |
| The transport seam has no way to send a reaction                                                                                                                                                     | `GatewayTransport`, `G/core/transport.rs`                                                                   |
| Each kind has its own state map, delivery hook, timeout loop and close function                                                                                                                      | `pending_approvals`, `pending_questions`, `DeliverHook::{ApprovalCard, QuestionCard}` in `G/core/engine.rs` |
| Lane C refuses every run and review card on a host with `NO_CARDS_TEXT`, through one port: `CardsPort::open(&CardAsk)`                                                                               | `agent/ports.rs`, `F/agent/rust/host_ports.rs` (lane C)                                                     |

What must stay true:

- A reaction in Matrix is never encrypted, also in an encrypted room (`matrix-sdk` 0.21, `room/futures.rs:403`), and names no device. The homeserver sees it and could forge one. The maintainer accepted that on 2026-12-25 "as long as reactions are only approval and denial and simple actions".
- A message from the user is encrypted and comes from a verified device.
- A Synapse homeserver allows an account 10 events at once and then one every 5 seconds by default (`rc_message`: `burst_count` 10, `per_second` 0.2; redactions count the same unless set apart). Every seeded reaction is an event.

## Decision Drivers

- One tap answers a card, and what can be tapped is already there.
- Every card looks and behaves the same, whatever raised it.
- The next kind of card is one entry in one place (DRY > SOLID > KISS).
- Autonomy over approvals: a card appears only where the desktop would show one, and what was approved for good never asks again.
- The user's own secrets never pass through Matrix.
- No new dependency.

## Considered Options

1. **One card model in the agent core, one registry of kinds, reactions put on by the bot (chosen).**
2. One more branch in the gateway for each kind: a notification, a map, a renderer and an answer method each.
3. Typed answers only (`!allow`, `!deny`), no reactions.
4. A Matrix poll or a widget with buttons.
5. Keep refusing in the room, and answer on a paired desktop.

## Decision Outcome

Chosen option: 1, because it is the only one that gives the one-tap answer the maintainer asked for on every client that shows reactions, and adds the next kind in one place. Today's structure already repeats each step twice; option 2 would repeat it five times.

### 1. One card, one registry

A card is plain data, built where the facts are and drawn by the gateway without knowing what raised it. New file `ST/agent/cards.rs`, Tauri-free:

```rust
pub struct CardView {
    /// One line. It stays when the card is closed.
    pub title: String,
    /// What the user needs to see to decide, in order.
    pub blocks: Vec<CardBlock>,
    /// The answers this card takes, in the order they are shown.
    pub offers: Vec<CardOffer>,
    /// Names of secrets the card needs and the host does not have. Names only.
    pub wants: Vec<String>,
}
pub enum CardBlock {
    Text(String),
    /// The agent's own words, always labelled as such.
    AgentSays(String),
    Code { lang: String, text: String },
}
pub struct CardOffer { pub choice: CardChoice, pub label: String }
pub enum CardChoice { Yes, YesStricter, ForChat, Always, No, Mute, Option(u8) }
pub enum CardReply {
    Chose(CardChoice),
    /// The picked options of each question, in order.
    Picked(Vec<Vec<usize>>),
    /// Nobody answered in time.
    Expired,
}

pub struct CardKindSpec {
    pub kind: CardKind,
    /// The card this event opens, if it is one of this kind.
    pub opened: fn(&AgentEvent, &CardCx<'_>) -> Option<OpenCard>,
    /// The card this event closes, and how it ended.
    pub closed: fn(&AgentEvent, &CardCx<'_>) -> Option<ClosedCard>,
    /// Gives the user's answer to whoever waits for it. May block; no session lock is held.
    pub answer: fn(&CardCx<'_>, card_id: &str, reply: &CardReply) -> Result<CardDone, String>,
}
pub static CARD_KINDS: &[CardKindSpec] = &[/* Permission, Question, Run, Secret, Review */];
```

`OpenCard` is `{ kind, id, view, questions: Vec<Question> }`: `questions` is empty for every kind but Question. `ClosedCard` is `{ id, end: CardEnd }`, and `CardDone` is `{ end: CardEnd }`, with `CardEnd` one of `Allowed`, `AllowedForChat`, `AlwaysAllowed`, `AllowedOnce` (asked to remember, could not be saved), `Denied`, `Answered(String)`, `Skipped`, `Saved`, `TimedOut`, `NotKept`, `Gone`. `CardCx` holds the session store, the window label, the chat id, the vault root, the points and the host. `CardKind` is lane C's enum of `Run`, `Secret` and `Review`, with `Permission` and `Question` added.

- **A feature's card (Review)** is not in the event stream: `CardWaiting` carries only its id. The gateway must not name `skills`, so the agent gets two provider points in `ST/agent/api.rs`: `CARD_VIEW: Provider<CardQuery, CardView>` (`agent.card-view`) and `CARD_ANSWER: Provider<CardAnswerAsk, Result<CardDone, String>>` (`agent.card-answer`). `CardQuery` is `{ root, chat_id, card_id, command }`; `CardAnswerAsk` adds `reply`. Another feature that raises cards answers the same two points and changes nothing in the gateway.
- **Closing a Review.** `CardWaiting { waiting: false }` is asked about again at `CARD_VIEW`: no answer means the card is gone and the room's copy closes; an answer means only the call stopped waiting and the card stays.
- **Two questions, two places.** `CARD_VIEW` is asked from the event sink, off the session's lock. `CardsPort::open` is asked under it, so it stays a plain memory lookup.

In the gateway, one `PendingCard` map and one `DeliverHook::Card` replace the two of each. They live in a new `G/core/cards.rs`, which also continues the split of `engine.rs` that the spec left open. A card is keyed by chat id and card id.

### 2. The reactions: one fixed vocabulary

| Reaction          | Choice        | Means                                                                          | Can also be typed    |
| ----------------- | ------------- | ------------------------------------------------------------------------------ | -------------------- |
| ✅                | `Yes`         | Yes, this once: allow, approve, keep, use the stored secret, or finish picking | `yes`, `allow`       |
| 🔒                | `YesStricter` | Yes, but stricter: folders read-only, or the skill without the network         | `stricter`           |
| 💬                | `ForChat`     | Yes, and don't ask again in this chat                                          | `chat`               |
| 🔁                | `Always`      | Yes, and don't ask again in this project                                       | `always`             |
| ❌                | `No`          | No: deny, skip, not now, discard                                               | `no`, `deny`, `skip` |
| 🔕                | `Mute`        | No, and don't ask for secrets again in this chat                               | `mute`               |
| 1️⃣ to 9️⃣, then 🔟 | `Option(n)`   | Option n of a question                                                         | the number           |

- The table is one constant in `G/core/cards.rs`, `FACES`. Nothing else names an emoji. `APPROVAL_ALLOW`, `APPROVAL_DENY` and `approval_reaction` go away.
- Always in the order of the table, with the numbers first on a question.
- A key is compared with every U+FE0F removed. Today only a trailing one is, and a number key has one in the middle.
- A key never comes from what a card says. An option's text would be readable by the homeserver.
- Each card ends with one line that says what its reactions do, from the offers' own labels: `✅ allow once · 💬 allow in this chat · ❌ deny`.
- A card takes only the reactions it offers. Any other is ignored and counted.

### 3. The bot puts the reactions on

- The card message is sent first. When the homeserver has given its event id, the card counts as open and its reactions are queued, in order. An answer counts from that moment: it does not wait for the reactions to be there.
- `GatewayTransport` gets `send_reaction`. In the Matrix adapter it is an ordinary `room.send` of a `ReactionEventContent` with a transaction id, so a repeated attempt adds nothing.
- **Reactions never hold up a message.** They wait in a queue of their own in the outbox, taken only when no message, edit or answer is ready. A failed one waits on that queue's own pause, with the outbox's `backoff_ms`, for at most `RETRY_ROUNDS_MAX` rounds. A final refusal (`Rejected`, for example a duplicate) drops that one.
- **If a reaction could not be added, the card still works.** The user can add the emoji by hand, or type the word. No line is posted about it.
- When the card is settled, its reactions that were not sent yet are dropped.
- **The bot's own reactions never count.** The adapter drops an event sent by its own account before anything else, without counting it as ignored. The engine's rule that only the chat's own user may answer is the second check.
- **On a restart nothing is seeded again.** The agent's process is gone, so an open card is closed with "No longer waiting", as today.

### 4. When a card is settled

The card is edited to its title and its outcome, one of: `Allowed`, `Allowed in this chat`, `Always allowed in this project`, `Allowed once: it could not be saved`, `Denied`, `Answered: <what was picked>`, `Skipped`, `Saved`, `Timed out`, `Not kept: no answer in time`, `No longer waiting`. **The reactions stay.**

Options: **leave them (chosen)**; the bot takes its own back, which looks tidier but costs as many events again. A card with four reactions would be 10 events instead of 6, which uses up the whole default allowance and delays the agent's answer that follows. It would also need every reaction's id kept over a restart. A later tap does nothing, and the card says how it ended.

### 5. The kinds

Everything a card shows is what the desktop card shows, no more.

| Kind                                               | Opens on                                            | Shows                                                                                                                                                                                                   | Offers                                                                                                   | Answered through                                                                         |
| -------------------------------------------------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| Permission (a tool, a file edit, a shell command)  | `PermissionRequest`                                 | The tool, who asks (`by`), the agent's words, the whole input, the rule that 💬 or 🔁 would save                                                                                                        | ✅ ❌; 💬 and 🔁 when the request offers a rule                                                          | `AgentSessions::permission`                                                              |
| Question                                           | `QuestionRequest`                                   | One question with its numbered options                                                                                                                                                                  | The numbers, ❌ skip; ✅ done when several can be picked                                                 | `AgentSessions::answer_question`                                                         |
| Python run (online, with secrets, or with folders) | `SecretRunRequest`                                  | What makes it ask (network, secret names, folders with their mode), the desktop's warning line, the code, the packages and files                                                                        | ✅ ❌; 💬 with secrets or folders; 🔁 with neither and not by the shell; 🔒 when a folder can be written | `AgentSessions::answer_secret_run`                                                       |
| Secrets                                            | `SecretRequest`                                     | The names, the agent's reason, and where to enter a value. Never a value                                                                                                                                | ❌ not now, 🔕; ✅ when every name is stored and can be granted                                          | `decline_secrets`, `mute_secret_asks`, or a grant and `finish_secret_row`; `secrets.put` |
| Skill create and update                            | `CardWaiting`, `skill_create` or `skill_update`     | The skill and its place; each new file whole, each changed file as a diff, unchanged ones by name; the script that made an update; network, run time, secret names; the warning about hidden characters | ✅ ❌; 🔒 when it asks for the network                                                                   | `CARD_ANSWER`, then `core::answer_review`                                                |
| Skill run                                          | `CardWaiting`, `skill_run`                          | Why it asks, the script, arguments, secret names, folders, files it reads; data files by path and size only                                                                                             | ✅ ❌; 💬 and 🔁 as `RunCard::for_chat` and `for_project` say; 🔒 when a folder can be written           | the same                                                                                 |
| "Keep these changes?"                              | `CardWaiting`, `skill_run`, a review of kind `keep` | The changed files by path and size; "Without an answer now they are not kept."                                                                                                                          | ✅ keep, ❌ discard; 💬 or 🔁 as `RunCard::only` says                                                    | the same                                                                                 |

What closes each card, besides an answer in the room, the deadline and `!stop`:

| Kind                         | The event                                                                                            | The closing edit                                                                                                               |
| ---------------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| Permission                   | `PermissionResolved`                                                                                 | `Allowed` or `Denied`                                                                                                          |
| Question                     | `QuestionResolved`                                                                                   | `Answered: …` or `Skipped`                                                                                                     |
| Python run                   | `SecretResolved`                                                                                     | `Approved`: `Allowed`; `Denied`: `Denied`; `Declined` (a newer run request of the chat replaced this one): `No longer waiting` |
| Secrets                      | `SecretResolved`; `SecretRowStored` only marks one name as stored                                    | `Saved`, `Granted` or `Replaced`: `Saved`; `Declined` (replaced in the same way): `No longer waiting`                          |
| Skill create, update and run | `CardWaiting { waiting: false }`, when `CARD_VIEW` no longer has the card (30 minutes, or withdrawn) | `No longer waiting`                                                                                                            |
| Keep                         | the same, when its call's time is up                                                                 | `Not kept: no answer in time`                                                                                                  |
| Every kind                   | The end of the session, a restart                                                                    | `No longer waiting`                                                                                                            |

An answer given in the room edits the card with that answer, and the event that follows finds no open card and does nothing. Runs and secrets share `SecretResolved`; the card's id tells which one it is. A `Declined` that finds its card still open did not come from the room: the core replaced the request.

- **Folder grants** are not a card of their own. They are rows of a run's or a skill's card. In the room 🔒 makes all of them read-only. One by one, "Allow writing here" and "Allow sockets" stay on the desktop: a folder that needs one of them runs without it.
- **Several questions** in one request are asked one after the other, each its own message with its own reactions. The agent is answered once, after the last. `1a 2b` goes away.
- **Several picks:** a number that is tapped is picked, and taking the reaction back unpicks it. ✅ sends the picks. With nothing picked the bot says "Pick a number first." and the card stays. For this the transport reports every deleted event of the user by its id, because the adapter cannot tell what the event was. The engine keeps the ids of the reactions that picked something on an open question, and ignores any other id.
- More than 10 options: the first 10 have a reaction, every one can be typed.

### 6. "Don't ask again" works from the room

A remembered approval means no card, in every mode. Without 💬 and 🔁 a user on a phone would answer the same card on every run, so they are offered wherever the desktop offers them.

On the desktop such a choice is confirmed in a native dialog, because a plugin in the app's window could press the card. A server has no window and no plugin. **On a host the user's reaction is that confirmation.** `secret_confirm` gets `struct AnsweredByUser`, a `Confirm` that says yes, used only where an answer came from the gateway. The host's `ApprovalsPort` then writes through the desktop's functions (`approve_always`, `approve_for_chat`, `approve_shell_always`, `approve_shell_for_chat`), and lane C's `NO_DIALOG` goes away. The stores, keys and limits are the desktop's. Where the answer cannot be saved, the action still runs this once and the card says so.

**Shell commands.** With `gateway.command-approvals` on, the shell gate asks for every command and lets no saved rule answer (`ShellPolicy::Gateway`, `ShellGate::answer_with`). A 🔁 there would be a promise nobody keeps. So the gate changes: a command covered by a rule of this chat or project runs with no card, after every hard refusal (secrets, the data folder, `.obsidian`, `.git`) was checked. With the setting off, every command is refused as today.

Options: **chat and project by reaction (chosen)**; only once and deny (safest, and asks for ever); the lasting one only by a typed word from a verified device (closes the forgery below, but one card would then work in two ways).

### 7. The answer is the result of the call

- The call that opened the card waits (`ipc::CARD_WAIT`, 100 seconds) and returns what happened. After that it says that it still waits, and the card stays open. A later answer does the action, and the agent hears the outcome as a note. Nothing here is new: the gateway gives its answer to the same waiter the desktop does.
- **Deadline:** `gateway.approval-timeout` (default 300 seconds), counted from when the card is in the room. It answers `CardReply::Expired`: nothing is done, and the agent reads `CARD_EXPIRED_TEXT`, not that the user said no. Where a card ends sooner by itself (a skill review after 30 minutes, "Keep these changes?" within its call) that end closes the room's copy too.
- **A card that asks for a secret's value has no deadline.** Five minutes are not enough to get to a desktop. It ends by an answer, `!stop`, the end of the chat or a restart.
- **`!stop`** answers every open card of the chat with no, then stops the turn. So do an archive, a delete, a move to another device and a user taken off the allowlist.
- **Nothing is asked twice.** The same call again waits on the card that is already open: the session holds that rule. A second event for an open card changes nothing in the room.
- If the room is gone, or the card cannot be delivered, the agent is told no at once or at the deadline, as today.

### 8. A secret's value is never typed in the room

The card names the secret and says: "Enter it in Writer: Settings > Server > Secrets. Never send it here." When the desktop has sent it (`secrets.put`), the card closes with `Saved`. A secret that is already stored needs no value: ✅ lets the agent use it.

- A skill's card can name a secret that is not stored. That name is then offered on the server's Secrets page while the card is open, and storing it does not answer the card.
- **A value sent by mistake is caught where it can be.** While a card waits for a value, a message that is one word and at least as long as the shortest secret the agent may use (`agent_min_value_bytes`) is not given to the agent and not written to the chat's note. The bot answers "Not sent to the agent: that looks like a secret. Enter it in Writer, and delete your message here." It never repeats the text. A value with spaces is not caught.

Options: **enter it on the desktop (chosen)**; take the next message as the value and delete it from the room. The second is quicker on a phone. But the decrypted message is already in the bot's own Matrix store and on every device of the user, and its hash in `replay.json`; a deletion in Matrix does not reach all of them. This is the one place where the better experience would expose the user's secret itself, which the rule of 2026-12-30 keeps protected.

### 9. Who can answer, and how

- **By reaction:** only the user the chat belongs to, who is on the allowlist, on an open card of that chat, in its encrypted room. The first answer counts. A reaction from anyone else, on a closed card or taken back later does nothing.
- **By text:** a message that is nothing but one of the card's words, its emoji or a number, from a verified device. It counts when exactly one card is open in the chat. With more, the bot says "More than one card is open: react on the one you mean." Every other message goes to the agent as before, except while a question is open, which asks for a number as today.
- The chat room's `!help` gets one line: "On a card: tap a reaction, or reply with its word." No command is added.

### 10. Long cards

One rule for all kinds, the one permission cards have today. A card that fits one message (`APPROVAL_CARD_MAX_CHARS`, 8,000 characters, and the size limit of an encrypted event) is one message. A longer one is sent whole in parts first, then a short card: "The full request is above." The reactions go on that last message. Over `MAX_PARTS` (64) the start is shown with `truncated — deny or use the desktop`, and only ❌ is offered: nobody approves what they could not see. A shell command follows the same rule, so `TooLongShell`, which refused a long command by itself, goes away.

Options: **parts, then a card (chosen)**; cut it short (the user approves what they cannot read); attach a file (attachments are parked in [`docs/ideas/gateway-attachments.md`](../ideas/gateway-attachments.md)).

### When no card is shown

The host's `agent.permission-mode`, the remembered approvals and the trust of a skill are asked first, by the same code as on the desktop. The gateway adds no card and takes none away. `CardsPort::open` on a host answers yes for a chat that has a room (`SessionOrigin::HostGateway`). A host chat without one still gets `NO_CARDS_TEXT`: nobody could answer there. No shipped path starts such a chat today.

**What is still refused without a card.** Addendum 3 says that nothing with a card on the desktop is refused on a server "for lack of one". These three are refused for another reason, and this ADR does not change them:

- **Shell commands while `gateway.command-approvals` is off**, which is its default. It is the owner's switch, not a missing card. With it on, the card is shown.
- **An edit of `.obsidian` or `.git`** by a file tool. The gateway refuses it as a rule of §6.7.
- **A Python script, a skill's script included, on the server image as it ships.** There the host is uid 1001 and the agent uid 1000, and lane C refuses every run (`pysandbox::on_host::REFUSAL`) until a run's results can be copied back safely between two users. The refusal comes before any card. So on that image the cards for a Python run, a skill run and "Keep these changes?" are not seen until that is solved; they work on a host that runs as one user. Skill create and update, secrets, questions and permissions work on both.

### Non-goals

- No Matrix widget or poll, no attachment, no new command, no new setting, no new dependency.
- No free text as the answer to a question ("Other" on the desktop).
- No answering of a server's card from the desktop pane that follows the chat.
- No choice for a single folder, and no picking among several rules: 💬 and 🔁 save the rule the card shows.

### Consequences

- Good, because every action that asks on the desktop can be answered from a phone with one tap.
- Good, because a new kind of card is one entry, or two points a feature answers. It gets the reactions, the deadline, the closing edit and the typed words with it.
- Good, because an unanswered card tells the agent the truth: nobody answered, not "the user refused".
- Bad, because an approval card is 4 to 7 Matrix events (the message, 2 to 5 reactions, the closing edit), and a question has one for each option: with 10 options where several can be picked it is 14, more than the 10 a default homeserver takes at once. Its last reactions then appear one every 5 seconds, and the numbers can be typed at once. On a homeserver with default limits, several cards in a row slow the bot to one event every 5 seconds. The reactions wait first, then messages. A self-hosted homeserver can lift the limit for the bot's account; the setup page should say so.
- Bad, because the closed card keeps its reactions.
- Bad, because "Keep these changes?" lives at most as long as its call. A user who does not have the phone in hand misses it and the changes are discarded. A skill card that already says the run may change its files avoids the second question.
- Bad, because three of the kinds stay out of reach on the shipped image until a script can run there.
- Neutral, because the reactions are plain text to the homeserver. It learns that a card was answered, and how, never about what.

### Security conflicts recorded

| The better experience, taken                             | The safer option                    | The risk accepted                                                                                                                                                                                         | What would reduce it later                                                                                             |
| -------------------------------------------------------- | ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| A run that uses a secret or the network is allowed by ✅ | A typed word from a verified device | A homeserver that forges a reaction of the user approves a run the agent asked for. The script could send the secret to any host. A forged reaction cannot start a run or change what it does             | Encrypted reactions in Matrix and its SDK; a setting that asks for the typed word on cards with secrets                |
| 💬 and 🔁 by one reaction                                | Once only, or a second step for 🔁  | The same forgery, and it lasts. The ruling of 2026-12-25 was for "approval and denial and simple actions"; this reads "always" as one of them. The entry is in the server's store, limited to the project | A list of a server's remembered approvals on the desktop, with Remove. Today removing one needs the server's own store |
| A saved shell rule runs with no card                     | Every command asks                  | A rule covers more than the command that was shown                                                                                                                                                        | The same list                                                                                                          |
| The code, the diff and the names are in the room         | "Open the desktop to read it"       | They stay in the room's history on the user's devices and, encrypted, on the homeserver                                                                                                                   | The room's own retention setting                                                                                       |

## Implementation Plan

After lane C is merged. It is lane G of phase 12.

- **Affected paths**
  - `ST/agent/cards.rs` (new): the types and `CARD_KINDS`, with the views and answers of the four kinds the core owns.
  - `ST/agent/api.rs`: `CARD_VIEW`, `CARD_ANSWER`.
  - `ST/agent/ports.rs`: `CardKind` gets `Permission` and `Question`; `CardsPort` stays.
  - `ST/agent/session.rs`, `ST/agent/runner.rs`: `expire_card`. `ST/agent/card_note.rs`: `CardNote::Expired`, whose text is `CARD_EXPIRED_TEXT`.
  - `ST/agent/permission_update.rs`: `offered`. `ST/agent/shell_gate.rs`: the saved rule under `ShellPolicy::Gateway`, and `apps/desktop/shared/shell-gate-vectors.json`.
  - `ST/secret_confirm.rs`: `AnsweredByUser`.
  - `F/agent/rust/host_ports.rs`: `Cards::open`, `Approvals`. `F/agent/rust/commands/session.rs`: the grant of a stored secret becomes a Tauri-free function both hosts call.
  - `F/skills/rust/{mod,core,commands,review}.rs`, `F/skills/feature.json`: the two points, with their `offNotes`. The steps of `skills_review_answer` after the root is known (`answer_review`, `hold_for_chat`, `tell_agent`) become one function for the command and the point.
  - `G/core/cards.rs` (new), `G/core/{agent,commands,engine,outbox,policy,render,transport,test_support}.rs`, `G/host_agent.rs`, `G/matrix/{matrix_transport,api_tests}.rs`.
  - `SPECs/server-mode-spec.md` §6.5 to §6.8 and §6.10, `.agents/skills/writer-cards/SKILL.md` (the native dialog is the desktop's; on a host the reaction is the confirmation), `.agents/skills/writer-server-mode-campaign/references/matrix-gateway.md`.
- **Seams**

```rust
// G/core/transport.rs, on GatewayTransport
/// Puts the bot's own reaction on a message. `txn_id` is the same for every attempt.
fn send_reaction(&self, room_id: &str, event_id: &str, key: &str, txn_id: &str)
    -> Result<(), TransportError>;
// and in TransportEvent: a user deleted an event. It may have been a reaction: the engine knows.
EventRemoved { room_id: RoomId, removed_event_id: EventId, sender: String },
// Contract of both: the bot's own events are never delivered.

// G/core/agent.rs, on AgentPort; replaces permission() and answer_question()
fn answer_card(&self, chat_id: &str, kind: CardKind, card_id: &str, reply: &CardReply)
    -> Result<CardDone, String>;
// and in AgentNotification; replaces PermissionRequest, PermissionResolved, QuestionRequest,
// QuestionResolved and the room's half of SecretRequest and SecretResolved
CardOpened(OpenCard),
CardClosed(ClosedCard),

// ST/agent/session.rs, on AgentSessions
/// The room's deadline passed: whoever waits on the card hears that nobody answered.
pub fn expire_card(&self, label: &str, chat_id: &str, card: &str) -> Result<(), Rejected>;

// ST/agent/permission_update.rs
pub struct Offered { pub for_chat: bool, pub for_project: bool, pub rules: Vec<String> }
pub fn offered(suggestions: &[Value]) -> Offered;
```

- `OpenCard` for a permission also carries `shell: bool` and the raw input, because the engine keeps two rules in front of every card: no shell card with `gateway.command-approvals` off, and no card for an edit of `.obsidian` or `.git` (`policy::touches_vault_config`). Turning the setting off still closes open shell cards.
- The list of open secret requests that `secrets.put` answers (`pending_secret_targets`) stays as it is. `Engine::pending_secret_names` (`G/core/engine.rs:1668`) also returns the `wants` of every open card, so a name leaves the list when its card closes.
- `offered` says in Rust what `permissionChoices` says in `F/agent/web/lib/tool-kinds.ts`. The two share test vectors, `apps/desktop/shared/permission-choices.json`, read by a test on each side. The warning about hidden characters exists only in the web (`src/lib/visible-chars.ts`) and gets a Rust twin the same way.
- **Dependencies**: none.
- **Patterns to follow**: `card_wait.rs` for every wait; the outbox for everything sent to a room; `points::provide` with a weak reference; `CARDS_OPEN` for the shape of a card point; `render::safe_fence` and `escape_md` for all text of the agent.
- **Patterns to avoid**: a match on the kind of a card in `G/`; an emoji outside `FACES`; a second timeout constant; an option's text, a name or a path in a reaction, a log line or a room name; a call to a point or a transport under the session's or the engine's lock; the gateway naming `skills`, `python` or `secrets`.
- **Configuration**: no new key. `gateway.approval-timeout` covers every card. Its description, "before it is denied", becomes "before it ends".
- **Migration**: none for stored files. `open_cards` in `state.json` keeps its shape, and cards of the last run are closed by the first start. Order: (1) the model and the registry, with permission and question cards moved onto it and no visible change; (2) the reactions and the typed words; (3) runs and secrets; (4) skills; (5) 💬 and 🔁 with the shell gate; (6) the secret typed by mistake and the names a skill lacks.
- **Fake transport** (`G/core/test_support.rs`): `reactions() -> Vec<(room, event, key)>`, `fail_next_reactions(n)`, `fail_reactions_with(Option<TransportErrorKind>)`, `BlockedOp::SendReaction`, `event_removed(..)`. It answers a repeated transaction id with the first result and a repeated key with `Rejected`, which is what a homeserver is expected to do (not verified).

### Verification

Through the engine on the fake transport (`G/core/tests.rs`):

- [ ] For every entry of `CARD_KINDS`: the card's message, then exactly its offers as reactions, in the order of `FACES`; each offered reaction gives the agent its `CardReply` once; every other key changes nothing. One table-driven test, which fails for a kind without a sample.
- [ ] A reaction sent by the bot's account, handed to the engine by hand, answers nothing. So does one from another allowlisted user, one on a closed card and one in another room.
- [ ] With `fail_reactions_with(RateLimited)`, a later message to the same room is sent with no pause, and the card can be answered by hand and by word.
- [ ] An answer before the reactions are sent drops the ones still waiting. A restart closes the card and sends no reaction.
- [ ] `1️⃣` with and without U+FE0F is option 1. Two picks, one taken back, then ✅ sends the other one. ✅ with no pick says so and keeps the card.
- [ ] Two questions are two messages, one after the other, and one answer to the agent.
- [ ] `yes`, `Deny` and `✅` as whole messages answer the only open card. "yes, but shorter" goes to the agent. With two cards open the word answers neither.
- [ ] For every row of the closing table: the event edits the card as the table says, and drops its `wants` from `pending_secret_names`.
- [ ] The deadline gives `Expired`. `!stop`, archive, delete, a move and an unlisted user give no. A card with a secret's value outlives the deadline.
- [ ] A one-word message of the minimum length, while a value is asked for, reaches neither `send` nor the note, and is not in the answer.
- [ ] A card over 8,000 characters: the parts put together are the whole text, and the reactions are on the last message only. Over 64 parts only ❌ is there and ✅ does nothing.
- [ ] A scan of `G/`: no emoji of `FACES` outside `core/cards.rs`, and no `skills`, `python` or `secrets` feature named.

Through the adapter on the canned Matrix API (`G/matrix/api_tests.rs`):

- [ ] `send_reaction` sends `m.reaction` with the event id and key. The bot's own reaction in a sync gives no event and no count. A user's redaction of a reaction gives `EventRemoved` with the reaction's id.

Through the real `ServeHost` with a fake agent program (`ST/serve/agent_host_tests.rs`, `G/shared_agent_tests.rs`):

- [ ] `skill_create`, `skill_update`, `skill_run`, an online `run_python` and `ask_user_for_secret` from a chat with a room each open one card, and ✅ gives the result in the same call: the skill is on disk, the script's output is in the answer. ❌ gives a refusal that says not to retry, and nothing is written. These replace `a_call_that_needs_a_card_is_refused_at_once_on_a_host`, which stays for a chat without a room.
- [ ] The same call twice while its card is open gives one card and one run.
- [ ] 🔁 on an online run without secrets and on a skill run: the next one in the same project opens no card, also after a restart. 💬: none in this chat, one in another.
- [ ] With command approvals on, a command covered by a saved rule runs with no card, on Claude and on OpenCode. One that names `.obsidian` is still refused.
- [ ] On a host whose agent is another user, `run_python` and `skill_run` are refused with `REFUSAL` and post no card; `skill_create` posts one.
- [ ] An answer after `CARD_WAIT` does the action once, and the agent hears the outcome. An expired card tells it that nobody answered.
- [ ] "Keep these changes?" with ✅ keeps, with ❌ and with no answer discards.
- [ ] A secret's value is in no message, edit, reaction, log line or note, checked with a marker value sent through `secrets.put`.

Only a real phone and homeserver can prove (before a release):

- [ ] In Element on iOS, Android and the web, and in one other client: the bot's reactions show on the card, in order, and a tap adds the user's own to the same one. The number keys do not split in two.
- [ ] How long four reactions take to appear on a homeserver with default limits, how long the 12 of a question with 10 options take, and whether two cards in a row are still usable.
- [ ] What the homeserver answers to the same reaction sent twice with another transaction id. The plan expects a final refusal, from memory of the Matrix specification.
- [ ] Whether the edit of the card keeps the reactions visible.
- [ ] Whether a reaction from the bot makes the phone notify. If it does, the card notifies five times instead of once, and this ADR is looked at again.
- [ ] A skill review of several messages is readable on a phone.

## Pros and Cons of the Options

### 1. One model, one registry, seeded reactions (chosen)

- Good, because the user sees what can be answered, and answers with a tap.
- Good, because five kinds share one path for sending, answering, expiring and closing.
- Bad, because the existing cards are moved first, which touches well-tested code.
- Bad, because every card costs several events.

### 2. One more branch per kind

- Good, because nothing that works is touched.
- Bad, because each kind repeats a map, a hook, a timeout and a close, and they drift. The gateway would have to know what a skill is.

### 3. Typed answers only

- Good, because a typed message is encrypted and comes from a verified device. It is the safest option.
- Good, because it costs one event per card.
- Bad, because the user has to know the words and type them on a phone. The maintainer asked for reactions. It stays as the second way.

### 4. A poll or a widget

- Good, because a poll has real buttons with labels.
- Bad, because its options would have to end as answers by the same rules, clients show polls differently, and a card with code does not fit in a poll's question. A widget needs a web page served to the client.

### 5. Answer on a paired desktop

- Good, because the desktop's cards and dialogs exist.
- Bad, because the user is away from the desktop: that is why they use the room.

## More Information

- **2026-12-31, amended by [cards in the room and on the desktop](2026-12-31-show-a-server-chats-cards-in-its-matrix-room-and-on-the-desktop-that-follows-it.md).** "Always" is ♾️ and not 🔁, no card ends by time (decision 7's deadline), and a desktop that follows the chat can answer (the third non-goal). Python and skill runs work on the image, so "What is still refused without a card" keeps only its first two points, the first outside auto mode.
- Not verified: that a homeserver refuses a duplicate reaction, and how clients show a bot's reactions.
- Read in the source and not run: the behaviour of `matrix-sdk` with reactions and redactions, and the path of a saved shell rule on both backends. The limits of Synapse are from its [configuration manual](https://element-hq.github.io/synapse/latest/usage/configuration/config_documentation.html), read on 2026-12-30.
- For the maintainer to look at, to be added to the review list in `TODOS.md` when this lands: decision 6 (a lasting approval by one reaction), decision 8 (a value is never typed in the room), and the table of security conflicts.
- Revisit when the Matrix SDK encrypts reactions, when a second gateway adapter exists (then the reactions of `FACES` belong to the adapter), or when the desktop can list and remove a server's remembered approvals.
- **2026-12-31, section 7 amended by "a night does not refuse anything"** ([cards in the room and on the desktop](2026-12-31-show-a-server-chats-cards-in-its-matrix-room-and-on-the-desktop-that-follows-it.md), section 5; decided in auto mode, review). A card the bot cannot deliver to its room is not refused. Only the room's copy is dropped: the card stays open for a desktop that follows the chat, goes to the chat's next room, and the control room says that the chat waits. The gateway itself says no only by policy (command approvals off, `.obsidian`, `.git`) and when the chat's note cannot be read.
