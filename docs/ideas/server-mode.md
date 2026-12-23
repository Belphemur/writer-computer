# Server mode: a chat gateway over Matrix

Status: **moved forward** (2026-12-22) to [SPECs/server-mode-spec.md](../../SPECs/server-mode-spec.md) and [ADR 2026-12-22](../decisions/2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) (the original 2026-12-03 idea text below is kept as history). The spec changed these parts (among others): self-hosted Docker only (hosted cloud is parked in [cloud-mode.md](cloud-mode.md)); setup and agent logins are driven from the desktop over a live TLS control channel; a chat has one owning device with an explicit handoff summary; `/new` runs only in one control room and creates a room per chat (never in a chat room); the gateway is the built-in feature `gateway` with an internal transport seam rather than a public provider point yet; archiving maps a chat archive to a bot line and leaving the room; the pairing code lives 10 minutes (not about 5) and is throttled per account; a pairing code is sent in an encrypted DM/room that the bot accepts from an unlisted user only while an unexpired, unused pairing code exists and only for `/pair <code>` (the pairing room, one live per code, which becomes the control room for a DM); unverified devices are ignored (not read-only at most); the gateway uses the host's configured `agent.permission-mode` (default `manual`, labelled "Ask before edit" in the pane) without overriding it, with shell policy enforced at the shell gate; "Always allow" from chat is deferred to a later phase.

The maintainer, 2026-12-03: first "a server mode with web ui that could be used on mobile directly and rely on git sync", then, after weighing a Telegram bot and end-to-end options: Matrix, a slim version, with an allowlist, and the agent chosen and switchable from the chat.

## Shape

A headless Writer (`writer serve`) runs on a machine that holds the vault, the agent CLIs and their logins. It is one more Git device: the agent's turn commits (existing Git points) reach the desktops through the vault's remote. A messaging gateway lets an allowed person chat with an agent in a chosen project from a phone. No web editor, no new frontend.

A web UI (the original idea) is far future work, not part of this idea: no phase here builds it.

## Why Matrix

- End-to-end encrypted rooms (Olm/Megolm), so no chat provider reads notes or replies. The host decrypts them, and the agent already talks to its own provider; the gain is against the messaging provider only.
- Self-hostable, mature Rust SDK (`matrix-sdk` with E2EE), good mobile clients (Element, Beeper).
- Verified devices give a real identity for approvals.

Telegram (bots cannot use secret chats), Slack, Discord and WhatsApp's business API are not end-to-end to the bot. Signal bots rely on unofficial tooling. A Telegram adapter may exist later as an explicit opt-in with a privacy warning.

## Shape in the code

A built-in feature (`features/gateway/`, its own kill switch, settings fragment) with a **gateway provider point** and Matrix as the first adapter, as the agent backends do. One core maps a chat to a project and a session, turns agent events into messages and messages into commands. Off, nothing changes.

- Reuses the agent pane's backend: `Session`, projects, the chat store, the Changes card and Undo, the per-turn Git commit.
- The Tauri-free `agent/` core stays the owner of the chat state machine; the gateway holds no second one.

## Who may talk: allowlist and pairing

1. **Allowlist** in Settings: Matrix IDs. Anyone else is ignored without a reply (not discoverable); invites from non-listed users are declined; only a count is logged.
2. **Pairing code** to add an account: Settings shows a one-time code, valid about 5 minutes. Sending `/pair <code>` to the bot adds that ID. No desktop notification flow.
3. **Verified devices:** one emoji verification with the bot. Only verified devices of an allowed user can approve tool calls; unverified ones are read-only at most.
4. The bot works only in encrypted rooms and refuses an unencrypted one. The room is a native Matrix room, never a bridged one (a bridge decrypts at the bridge).

## Choosing and switching the agent

The chat picks the backend, the project and the model through commands, over the same registry the app uses (`agent.backends`, Claude and OpenCode today, any later backend for free):

- `/agent` lists the backends; `/agent opencode` switches the current chat's backend.
- `/project <name>` picks the project; `/new` starts a chat; `/chats` resumes one.
- `/model` lists and sets a model where the backend has several.
- A default backend and project per room live in the settings.
- Switching starts a new chat in that backend, never reuses a session across backends, and says so.

## Permissions

- Each tool request is a message naming the exact tool and arguments, answered by a reaction or reply (Approve / Deny); a custom event type can later render real buttons.
- The mode comes from the app's permission modes; the default from a phone is read-only or edit-only. Bash and other command tools are off unless turned on for the gateway, and a request times out as Deny.
- The "Always allow" rule uses the neutral permission update, so it behaves as in the app.
- Secrets never pass through the chat. A secret request tells you to enter it on the host (the separate entry window); the gateway never carries a value.
- Chat text is never logged.

## Output

The Changes card becomes text: files touched, a short summary, a diff snippet for small changes, and a note to review on the desktop for large ones. Long replies are split. Voice notes and photos become attachments where the backend accepts them.

## What is hard

1. **A headless runner.** The agent core is Tauri-free, but session state, hooks and the feature plumbing live in the Tauri half; `writer serve` needs them without a window.
2. **A host** someone runs and keeps logged in to the agent CLIs: a support surface the app has never had.
3. **Remote code execution by design.** Everything under "Who may talk" and "Permissions" is the security boundary; it needs the adversarial review pass.
4. **Sync is not live.** Changes reach other devices on the Git cadence.
5. **The Matrix bot needs its own account.** Beeper is a good client for the human side; whether it offers bot accounts is unverified, so assume a homeserver of your own or a public one.

## What to prove first

- A headless runner that drives one chat end to end without a window.
- Matrix E2EE with device verification from the Rust SDK, including refusing unencrypted rooms.
- That an approval over reactions is clear enough to be safe on a phone.

## Rough size

- **Phase 1:** headless runner, Matrix adapter, allowlist and pairing, project and agent commands, read-only and edit-only modes. Medium to large.
- **Phase 2:** command tools with approvals, attachments, voice, resumable chats.
- **Phase 3:** other adapters (Telegram as an opt-in).

Out of scope: a web UI. If it is ever wanted, it is a separate idea over the same headless runner.

## Decisions waiting for the maintainer

- Self-hosted only, or ever hosted by us.
- Whether command tools (Bash) may ever be approved from a phone.
- Whether a Telegram adapter is allowed, as an opt-in.
