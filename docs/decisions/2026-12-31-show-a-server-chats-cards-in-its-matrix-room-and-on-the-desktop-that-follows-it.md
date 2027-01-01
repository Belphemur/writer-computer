---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Show a server chat's cards in its Matrix room and on the desktop that follows it

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §3.6, §4.3 to §4.5, §6.5 to §6.8, §9.2 Phase 15. Lane 3 of [phase 15](../../.agents/skills/writer-server-mode-campaign/references/phase-15-server-parity.md).

**Amends** [show every approval card in the Matrix room](2026-12-30-show-every-approval-card-in-the-matrix-room-with-its-reactions-already-on-it.md), which is accepted and not built yet: its card model, its registry of kinds and its room side are the base of this one. **Changed here:** "always" is ♾️ and no longer 🔁; a card has no deadline; and its non-goal "No answering of a server's card from the desktop pane that follows the chat" is reversed. Keeps the contract of [`writer-cards`](../../.agents/skills/writer-cards/SKILL.md): the call waits, and the answer is its result.

**What the maintainer decided (2026-12-31):**

- "We need to be able to show cards, either through the gateway or the remote control in the desktop depending where the chat was started from."
- "Reactions are enough for all cases too."
- To the lead's proposal below, "The rest is approved this make sense":
  - a chat bound to a room shows its card in the room, with ✅ once, ♾️ always and ❌ refuse already on it;
  - a chat the desktop started on the server or moved there shows it in the desktop's pane, over the control connection;
  - a room's chat that a desktop also follows shows it in both. The first answer wins and the other copy is marked answered;
  - with nobody there the call waits; Stop always works; if there is a gateway, the control room gets one line that a chat needs the user;
  - a secret's value is never typed in a room: that card points to the desktop's secret window;
  - in auto mode only changed skills and Python runs that use secrets make a card.

How it is built was designed here and is marked **(decided in auto mode, review)**. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`, `G/` is `F/gateway/rust/`.

## Context and Problem Statement

A server refuses nearly every action that needs a card (`NO_CARDS_TEXT`, `Cards::open` in `F/agent/rust/host_ports.rs`), and every lasting approval (`NO_DIALOG`). Only a room's request for a secret is let through. In the default mode for skills (`suggest`) an agent on a server can therefore create none. The 2026-12-30 decision covers the room. Where is a card shown when the chat has no room, or when two people-facing places show the chat at once?

What is there to build on: a desktop that follows a server's chat already gets each event of it, cards included (`ST/agent/follow.rs`, `follow.subscribe`), and draws them read-only. The control channel has typed commands and carries `chat.action`.

## Considered Options

1. **One open card in the agent core, shown wherever the chat is shown (chosen).**
2. The room only, as decided on 2026-12-30.
3. The place where the chat started only: a room's chat never on the desktop.
4. Every card on every paired desktop, whichever chat is open.

## Decision Outcome

Chosen option: 1, the approved proposal. A card belongs to the chat, and the room and the pane are two views of it. Option 3 is what the first sentence says by itself; the approved proposal is wider.

### 1. Where a card is shown

| The chat                                   | Room | Desktop pane that follows it | Nobody there                                                 |
| ------------------------------------------ | ---- | ---------------------------- | ------------------------------------------------------------ |
| Bound to a room                            | yes  | yes                          | The card is in the room and waits                            |
| Started from, or moved there by, a desktop | no   | yes                          | The call waits. With a gateway: one line in the control room |

- `CardsPort::open` on a host answers yes for every chat, for the origins `HostGateway` and `HostControl`. `NO_CARDS_TEXT` and its handling in `python` and `skills` go.
- **The line in the control room** is sent once for each waiting card, when no desktop follows the chat, and names the chat, not the content: `"<chat>" needs an answer: open it in Writer.` It is edited to "Answered" at the end. With no gateway nothing is sent; the desktop shows the waiting card when it opens the chat.
- A desktop that follows later gets the open card with the follow's snapshot.

### 2. One answer

- The open card lives in the agent's session, as on the desktop. Both views call one function, which takes the card out before it does anything. **The second answer finds no card** and hears "Already answered"; nothing runs twice.
- The event that closes the card closes the other copy: the room edits its message (`Allowed`, …), the pane marks its card. The text says where: "Answered in the room", "Answered on <desktop>".
- An answer that arrives when the connection is lost counts if it reached the server. The pane shows its card as pending until the event comes; it never shows a result by itself. After a new connection the snapshot decides.
- From the desktop: one new control command, `chat.card.answer { chat, card, reply }`. `reply` is the `CardReply` of the 2026-12-30 decision, so the kinds are answered by the same registry. The pane uses the answers its card has today, through the `agentRemoteChats` point; nothing in the pane names a server.

### 3. The reactions

- The table of the 2026-12-30 decision stays, with one change: **♾️ is `Always`** ("yes, and don't ask again in this project"), and 🔁 goes. ♾️ is written U+267E and U+FE0F and is compared without U+FE0F, like the number keys.
- ✅, ♾️ and ❌ are on every card that offers those answers. A card that offers more (numbers for a question, 💬 for this chat, 🔒 stricter, 🔕) has those too, as decided on 2026-12-30.
- **A reaction answers every card that can be in a room, with no exception** ("Reactions are enough for all cases too"), a Python run with secrets included. Only typing a secret's value cannot happen there, and that is entering data, not an answer.

### 4. Where a lasting approval is stored, and who confirms it

- It is written by the server's `ApprovalsPort`, with the desktop's own functions, into the server's secret store: "Always allow" for a secret, shell rules, folder choices and the trust of a skill, limited to the project. "For this chat" is in memory. `NO_DIALOG` goes. What the agent could do to that store is in the [secrets decision](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md), section 5.
- **From the room, the reaction is the confirmation.** A server has no window and no plugin that could press a button.
- **From the desktop, the native dialog stays.** A plugin in the pane's window could press the card, so the app asks through `ConfirmPort` before it sends a lasting answer, as for a chat of its own. The server takes the answer from a paired desktop as confirmed.

### 5. The call waits

- **No card ends by time.** `gateway.approval-timeout` (300 seconds today) no longer ends a card and is removed, with `CardReply::Expired` and `CARD_EXPIRED_TEXT` of the 2026-12-30 decision. A stored value is ignored. The user's night is longer than five minutes.
- The call that opened the card holds its answer for as long as the backend lets a tool call wait. Today Writer answers after `ipc::CARD_WAIT` (100 seconds) that it still waits, keeps the card, and tells the agent the outcome as a note. That stays: a backend with its own limit would cut the call and lose the answer.
- What ends an open card: an answer, Stop (in the room `!stop`, in the pane the button), the end of the chat, a restart. All close both copies.
- **"Keep these changes?" ends with its call**, as on the desktop: the run's results exist only that long. This is the one card that nobody can answer an hour later. The room's copy says so.
- A server with no room and no desktop paired waits as well. That is not a dead end: a desktop that connects finds the card.

### 6. When a card is made

The server's permission mode decides, with the desktop's code. In auto mode two kinds are left: a skill that is created, changed or runs changed files, and a Python run that uses secrets. `auto-create` of skills in `suggest` mode opens the review card, so skills can be created on a server. Shell commands in auto mode are the [tools decision](2026-12-31-give-every-agent-on-a-server-all-of-writers-tools-over-the-desktops-own-route.md), section 4.

### Non-goals

- No push message of a desktop that is closed, no e-mail.
- No card of a chat that runs on the desktop in a room.
- No list of a server's lasting approvals with Remove in this phase. It is more wanted now than before (see the risk below).
- No choice of which place gets the card.

### Consequences

- Good, because an agent on a server can do what it does on the desktop, and the user answers where they are.
- Good, because the pane's cards for a followed chat are the ones it has.
- Good, because a night does not refuse anything.
- Bad, because a chat can stand still for a day on a card nobody saw. The line in the control room is all that says so.
- Bad, because an open card holds an agent's process. The limit on processes for a server counts it.

### Risk recorded

**Reactions in Matrix are not end-to-end encrypted**, also in an encrypted room, and name no device. A homeserver sees them and could forge one. A forged ✅ approves what the agent asked for, a Python run with a secret included; a forged ♾️ does it for the whole project, for good. It cannot start anything the agent did not ask for. The maintainer accepted this for every card. A user who runs their own homeserver trusts themselves. A typed word from a verified device stays the encrypted way to answer.

## Implementation Plan

- **Affected paths**
  - `ST/agent/cards.rs` (new), `ST/agent/{api,ports,session,runner,card_note}.rs`: the model of the 2026-12-30 decision and the single take of a card. `ST/secret_confirm.rs`: `AnsweredByUser`.
  - `F/agent/rust/host_ports.rs`: `Cards`, `Approvals`. `F/python/rust/ipc.rs`, `F/skills/rust/{ipc,keep}.rs`: the branches on `NO_CARDS_TEXT`.
  - `ST/control/{commands,protocol}.rs`: `chat.card.answer`; the open cards in `FollowSnapshot`.
  - `F/server/rust/{commands,connection}.rs`, `F/server/web/`, `apps/desktop/src/lib/features/remote-chats.ts`, `F/agent/web/`: the answer of a followed chat; the native dialog before a lasting one.
  - `G/core/{cards,agent,commands,engine,outbox,policy,render,transport,config}.rs`, `G/host_agent.rs`, `G/matrix/`, `F/gateway/settings.schema.json`: the room side, ♾️, no deadline, the control room's line.
  - `.agents/skills/writer-cards/SKILL.md`, `references/matrix-gateway.md`.
- **Dependencies**: none.
- **Order**: (1) the model with permission and question cards moved to it, no visible change; (2) the control command and the pane; (3) the reactions in the room; (4) runs, secrets and skills in both; (5) lasting approvals; (6) the control room's line. Steps 1, 3, 4 and 5 are the steps of the 2026-12-30 plan.
- **Patterns to avoid**: a second copy of the state of a card in the pane or in the gateway; an answer that is shown before the server said so; the gateway or the pane matching on the kind of a card; the text of a card in the control room.

### Verification

The room's checks of the 2026-12-30 decision hold, with ♾️ for 🔁 and without those about the deadline. In addition, through a real `ServeHost` with a fake agent:

- [ ] For each kind of card and each of the two origins: the call waits, an answer from the pane gives its result in the same call, and one from the room does. Table-driven from `CARD_KINDS`.
- [ ] Both answer at the same time, 100 times: one action, one "Already answered", both copies closed with the same outcome.
- [ ] No answer for longer than every old limit (a fake clock): the card is open, the agent was told that it waits, and an answer then does the action once.
- [ ] Stop closes both copies and the call ends. A lost connection changes nothing, and the next snapshot has the card.
- [ ] `skill_create` in `suggest` mode on a server writes the skill after ✅ and nothing after ❌.
- [ ] ♾️ from the room and "Always allow" from the pane give the same entry in the store; the next run asks nothing, also after a restart. "Always allow" with a "no" in the native dialog sends nothing.
- [ ] In auto mode, over a table of every tool: a card for the two kinds only.
- [ ] With no desktop following and a gateway: one line for one card, with no text of the card in it. With no gateway: none, and nothing fails.
- [ ] No message, edit or line in a room or log holds a secret's value (a marker value).

Only real programs can prove (before a release):

- [ ] A card answered from a phone, and one from a desktop in a real window, for the same chat.
- [ ] How ♾️ looks and whether a tap joins the bot's own in Element on iOS, Android and the web: clients may write it with or without U+FE0F.
- [ ] How long Claude and OpenCode let a call wait.

## Pros and Cons of the Options

### 1. One card, two views (chosen)

- Good, because nothing is decided twice and the next place to show a card is one more view.
- Bad, because the session's state must be right under two answers at once.

### 2. The room only

- Good, because it is designed already.
- Bad, because a chat without a room can never do anything that asks.

### 3. Where the chat started only

- Good, because there is one copy and no race.
- Bad, because a user who sits at the desktop and follows a room's chat has to take the phone.

### 4. Every paired desktop

- Good, because no card is missed.
- Bad, because a computer that is shared or far away shows cards nobody there asked for.

## More Information

- "The call waits" and the 100 seconds of `CARD_WAIT` are not the same thing. The maintainer's words are met for the user (the card stays, the answer acts). For the agent the call itself still returns early with "still waiting". To be looked at.
- Revisit when the Matrix SDK encrypts reactions, or when a server's lasting approvals can be listed and removed.
- **2026-12-31, as built (phase 15 lane 3), section 6 (decided in auto mode, review).** Auto mode opens the same cards on a server as on the desktop, which is more than the ruling named: an online `run_python` without a secret, a run with a secret or a home folder, `ask_user_for_secret`, `skill_create` and `skill_update` (unless `agent.skills.auto-create`), a `skill_run` that is unapproved, changed or has secrets, and "Keep these changes?". A shell command: see [all of Writer's tools](2026-12-31-give-every-agent-on-a-server-all-of-writers-tools-over-the-desktops-own-route.md).
- **2026-12-31, as built, two corrections (decided in auto mode, review).** "The pane's cards for a followed chat are the ones it has" does not hold: a followed chat shows every card with one generic component, which takes no free text. And the control channel has two commands for a card, not one: `chat.card.view` beside the answer.
- **2027-01-01, section 4 (decided in auto mode, review): an "Always" for a tool that is not the shell is in the server's secret store too.** As first built it went to the backend: Claude wrote it into `<project>/.claude/settings.local.json` and OpenCode into its own saved rules, both of which an agent of the server can write, so an agent could allow itself tools or give Claude a hook.
  - Writer now keeps the rule as the card showed it (`WebFetch(domain:example.com)`, or the tool alone), by project, in a list of its own beside the shell rules and within the same limits (`PluginSecrets::tool_rules`). The backend is told to allow this one call and nothing more. "For this chat" is the backend's own, in memory, as before.
  - A later request is answered with no card, in every mode that asks, when every rule of one of the backend's own suggestions for it is covered by a kept rule (`permission_update::covered_by_tools`): the same rule, the whole tool, or something below a kept folder. What a backend would match in another way asks again. So does a file reached through a link, unless the whole tool is allowed, and a call that names the vault's configuration, whatever the rule.
  - An unattended chat no longer writes `.claude/settings.json` and `.claude/settings.local.json` of any folder. They are in the one list with `.obsidian` and `.git` (`vault_ops::is_unattended_protected`), which Claude's edit hook, OpenCode's edits, the gateway and the shell gate read. The shell gate sees a line that spells the path; one that first changes into `.claude`, or writes the name as a pattern, follows the other rules for shell commands.
  - Rules a server wrote into `settings.local.json` before this stay, and Claude still follows them. They are not moved. Rules saved by OpenCode stay in the same way.
  - The desktop is unchanged.
  - Alternatives: leave the file as it was and only refuse the agent's writes to it (Claude's own write would then be the one exception, and OpenCode's rules would stay open), or hand the kept rules to Claude at each start with `--allowedTools` (it would match them its own way, but a rule given in a chat would count only from the next start, and OpenCode has no such argument).
