---
status: accepted
date: 2026-12-22
decision-makers: Writer maintainers
---

# Run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel

## Context and Problem Statement

Writer is a Tauri desktop app whose agent core (`apps/desktop/src-tauri/src/agent/`: `Session`, `AgentSessions`, chat notes, projects, the event types) and git/history/index engines are Tauri-runtime-free (`cli` is not Tauri-type-free: `cli/mcp.rs` names `tauri::Wry` only as a type), but whose **glue** is not: `Feature<R>` hooks, `features::install`/`lifecycle`, `points::extend/provide`, the agent feature's ports and the session-start assembly all take an `AppHandle<R>` (`features/mod.rs:313-409`, `features/lifecycle.rs`, `features/points.rs:179-235`, `features/agent/rust/mod.rs:208-283`, `features/agent/rust/commands/session.rs`). A headless agent host does not exist yet: there is no `writer serve`, no network listener for control, no Docker packaging (only `packaging/arch/PKGBUILD.in`), and no gateway feature.

Chat notes are written by the web pane: `features/agent/web/lib/chat-persist.ts` + `chat-note.ts` fold `AgentEvent`s into markdown and send it to `agent_save_chat`; `agent/chat_store.rs` owns the file format, atomic writes and frontmatter patching, but not the event fold. A headless host has no pane.

Two other facts shape the problem:

- **Ownership.** The maintainer requires that one device owns a chat at a time (100% rule): the chat note has one writer, and an ownership change asks the current agent for a compaction summary (the existing chat-branch mechanism, `agent/branch.rs`: `summarize` with sections Goal/Decisions/Work done/Files changed/Open items, 12k input cap, 16k output cap, replay fallback, `branch_notes`). A CLI session id is machine-local (`claude --resume`), so a cross-device handoff always starts a fresh session seeded from that summary. Git sync reaches other devices late, not live: following a chat running elsewhere needs a live channel.
- **Who may drive a host.** The maintainer's parked idea ([`docs/ideas/server-mode.md`](../../docs/ideas/server-mode.md)) proposed a Matrix chat gateway: encrypted rooms only, allowlist + pairing code, verified devices, approvals over reactions, secrets never in chat. On 2026-12-22 the maintainer approved self-hosted server mode with a Docker image run with `writer serve` and set up from the desktop, agent logins forwarded from the desktop during setup, live desktop follow, `writer serve` as a CLI mode, the official `matrix-sdk` 0.21 as a dependency ("Dependency on official rust matrix sdk is good"), `/new` in one control room creating an encrypted room per chat, room↔chat archive mapping defined both ways (Matrix has no standard room-archive event), and hosted cloud mode parked in `docs/ideas/cloud-mode.md`.

So: how does the Tauri-free core run without a window, who writes notes on a host, how is a chat's single writer fenced and handed over with a summary, what carries live follow and setup between desktop and host, how does the Matrix gateway fit as a built-in feature, and how is the host packaged and configured without adding an unnecessary server or Docker stack?

## Decision Drivers

- One source of truth per piece of knowledge (`.agents/skills/engineering-philosophy/SKILL.md`, DRY > SOLID > KISS; `docs/consolidation.md`): one feature registry and composition root; one chat-note format owner; one event schema; one control protocol built on the typed framework; one handoff flow for same-machine and cross-machine.
- One writer per chat at a time, enforced by the data, not by hope; explicit handoff with agent-written compaction; no takeover of an unreachable owner that can produce two writers.
- Privacy by default (`docs/soul.md`): chat text, titles, tool arguments, paths and secrets never in logs; Matrix is E2EE and encrypted-only; secrets never pass through chat; credentials forwarded only over an authenticated encrypted control channel.
- The gateway must stay optional and contained (`SPECs/builtin-plugins-spec.md`): a built-in feature with a kill switch, its own network client, crash containment; core and the desktop web never import `matrix-sdk`.
- Small, maintained dependencies, licenses compatible with Apache-2.0/MIT; no new server stack when the crate already has tokio, rustls, MessagePack framing and a typed command framework (ADR [2026-12-20](2026-12-20-move-the-cli-to-app-socket-to-length-prefixed-messagepack-with-one-typed-command-framework.md)).
- The host is remote code execution by design (agents with tools); every control surface is authenticated, typed, minimal, and fails closed.
- Self-hosted Docker now; hosted cloud clearly parked, not half-built.
- No new dependency without a recorded decision; `matrix-sdk` is approved, anything else is flagged here with alternatives.

## Considered Options

**Headless runner**

1. A Tauri-free `Host` port behind the existing feature trait, lifecycle, points and composition root; one registry serving both desktop (`TauriHost`) and headless (`ServeHost`); `writer serve` in the existing binary.
2. Run the Tauri app with no window (`--server`): reuse all glue untouched.
3. Split a separate Tauri-free `writer-core` crate and a `writer-server` binary (a second composition root or a crate split).

**Chat-note persistence on the host**

1. A pure Rust fold (`agent/chat_fold.rs`) + writer, pinned byte-for-byte to the TypeScript pane fold by shared golden fixtures.
2. Run the existing TypeScript fold in a sidecar JS runtime inside the host image.
3. Only the pane writes notes (host chats have no notes without a window) — unacceptable, listed because it is the status quo.

**Ownership model**

1. Synced frontmatter `writer-chat-owner`, `writer-chat-owner-epoch`, `writer-chat-owner-at`; live lease (session + epoch fence), no timed lease in the note; explicit handoff; unreachable owners are never taken over (branch a new chat instead).
2. Device-local lease file / sidecar or a timed lease in the note (heartbeat or expiry).
3. Takeover allowed after a timeout when the owner is unreachable (optimistic single writer).

**Control channel (desktop ↔ host)**

1. Reuse the MessagePack frames and typed `Rpc`/`Endpoint` framework over TLS in a persistent, multiplexed session initiated by the desktop outward; pairing code + pinned host certificate + per-device tokens; server push for follow and handoff requests.
2. HTTP/JSON + WebSocket server (axum/hyper are in `Cargo.lock` but not direct dependencies).
3. Use Matrix rooms as the control relay.
4. SSH tunnel to the host and speak the existing local `ipc/` socket.

**Gateway placement**

1. Built-in feature `features/gateway/` with its Tauri-free core and an internal `GatewayTransport` trait implemented by `matrix-sdk` (no cross-feature provider point yet).
2. Built-in feature with a public `gateway.transports` provider point like `agent.backends` and a separate adapter feature.
3. Put the gateway in core.

**Archive mapping**

1. The chat note's `writer-chat-archived-at` is the source of truth; archiving posts a short line and the bot leaves the room; `/open` binds a new room; client-side Matrix archive is acknowledged as invisible.
2. A custom Matrix room state event (`com.example.archive`) as the trigger.
3. Only client-side archive, no bot action.

**Distribution, setup and agent logins**

1. Self-hosted Docker image built from the same Linux release binary; desktop setup drives `docker` CLI (local or remote context) and the TLS control channel; agent logins are produced by the agents' own CLIs on the desktop and forwarded over control; host keeps them in a 0600 file secret store; hosted cloud parked.
2. Manual server install and instructions (no desktop setup).
3. Hosted Writer cloud (parked).
4. Desktop copies a server binary over SSH and runs it (no Docker).

**Dependencies**

1. Approved: `matrix-sdk 0.21.0` (+ its sqlite store). New: `rcgen` for the host's self-signed TLS certificate, `tokio-rustls` declared directly (already in `Cargo.lock` via `reqwest`), tokio `io-util` feature. No Docker/HTTP/SSH client crate (invoke CLIs through the existing bounded runner).
2. Avoid `rcgen`: ship one baked-in certificate/key pair (rejected: shared private key makes pinning meaningless) or shell out to `openssl` (rejected: not guaranteed on macOS/Linux hosts).

## Decision Outcome

Chosen options: **Headless 1, Persistence 1, Ownership 1, Control 1, Gateway 1, Archive 1, Distribution 1, Dependencies 1.** Implementation detail lives in [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md); this record keeps the decisions and their trade-offs.

### 1. Headless runner: a Tauri-free `Host` behind the one feature registry and composition root

- Add `features::host::Host`, a Tauri-free port with what feature hooks and cores need: app data dir, app version, global/workspace settings reads, event emission, secrets (`SecretBackend`), `Points`, the open workspace root. `TauriHost<R>` wraps `AppHandle<R>`; `ServeHost` is built from `--data-dir`, `--vault` and the settings file.
- Move the feature lifecycle state (`Containment`, `Running`, `Points`, `Boot`) out of Tauri managed state into a Tauri-free `features::runtime::Features` value owned by the composition root; `features::install`, `features::lifecycle`, `points::extend/provide` and the feature scope run against it. Feature hooks take `&dyn Host` + `&FeatureScope`; `Feature` loses the runtime generic and becomes object-safe, with `invoke_handler` and `FeatureScope::listen` on a Tauri-only `TauriFeature<R: Runtime>` extension trait (`registry()` + `tauri_registry::<R>()`; `cli/mcp.rs` drops the `tauri::Wry` type, `contract_tests.rs`/`lifecycle_tests.rs`/`ipc_tests.rs` use the split registry in step 1). `ServeHost` also implements `ipc::Host` (`ServeIpcHost`, window methods unavailable) for `AppLink`/`DirectLink`. `ipc::registry` `Call`/`Ctx` stay over `Arc<dyn Host>` (no second context type, no generic parameter on `Rpc`/`Adapted<T>`); the control table builds a `Call` from `ServeIpcHost` through `Call::for_control(host, vault)` (no `Endpoint`/`Routing` on control calls), so one `Rpc` + `Adapted<T>` serves desktop IPC, CLI MCP and control with no duplicated command code. One start/stop path serves both hosts.
- `feature.json` gains an optional `"headless": true`, meaning host-only: `writer serve` starts enabled headless features; the desktop skips them even when their switch is on and excludes their settings fragments from the desktop schema/UI on both sides from the one manifest flag (Rust `settings_fragments_of` vs `config::settings_schema()`, and the TS builders `src/lib/settings-schema.ts`, `src/hooks/use-feature-sections.ts`, `src/components/settings-panel/settings-sections.ts` reading `FeatureManifest.headless` in `src/lib/features/types.ts`; `features.gateway.enabled` stays in the shared schema). `features/lifecycle_tests.rs` covers default-off registered features (gateway with its switch flipped on), `contract_tests.rs` and the TS `apps/desktop/tests/features-contract.test.ts` expect the split, and `serve/` reads the manifest flag instead of naming an id. Phase 1 headless: `agent`, `git`, `skills`, `python`, `gateway`.
- `writer serve` is a top-level mode of the existing `writer` CLI in the same binary (`main.rs` multi-call dispatch → `writer_cli`/`cli`); sub-modes `writer serve pair` and `writer serve health`. One implicit label `serve` stands in for the Tauri window label. One vault per process. Global settings from `<data-dir>/config`, workspace settings from `.writer/config` (existing `config.rs`). Host secrets use a new 0600 file `SecretBackend` behind the existing `PluginSecrets`/`features::secrets` rules (a container has no OS keychain).
- Extract the session-start assembly from the Tauri command glue (`features/agent/rust/commands/session.rs`) into a Tauri-free function feeding `StartParams`/`AgentSessions` for both the desktop and the host; the host supplies host-backed ports (`SettingsPort`, approvals/secret store, gate data, project library, chat port, app link over the host's IPC/CLI dispatcher).
- Logging is the existing pipeline (`logging.rs`) with a host init taking the data dir and the `writer` prefix — `logging::install(prefix, panic_hook)` (`src/logging.rs:464-500`) gains a directory parameter over `logging::build(dir, prefix, level)` (`:388`), keeping its one-shot `INSTALLED` guard — (3 daily files per prefix; log targets are the JSON target field), redaction, and the grown `WATCHABLE_TARGETS` (`git`, `serve`, `agent`, `gateway`, `control`); the host writes under `<data-dir>/logs/` only; startup/SIGTERM/SIGINT use the existing `close.rs` budgets; `features::recovery` runs on start.

### 2. Chat-note persistence on the host: a Rust fold pinned to the pane by shared goldens

- New Tauri-free `agent/chat_fold.rs` mirrors `chat-persist.ts` + `chat-note.ts`: pure `NoteState`, `record_send`, `mark_delivered`, `unrecord_send`, `record_steer`, `record_events`, `build_note`, plus owner/epoch fields. `agent/chat_note_writer.rs` writes per chat through `chat_store::save_with` with the same debounce/single-flight rules as `chat-saver.ts`.
- The host feeds the fold from the same per-chat `AgentEventEnvelope` sink (`AgentSessions::start` sink) used for followers and the gateway, and from accepted sends/steers. The host implements `ChatPort` (`session_started`, `session_replaced`, `replay_seed`) with it; the desktop installs `DesktopChats` (same port, `agent/ports.rs`) in the shared launch assembly so both owners share one seed rule: the runner asks `replay_seed(root, chat_id, reason)` on every fresh start with the reason (`FreshStart::{FirstStart, Handoff, ReplacedMissing}`, `runner.rs` keeping `replaced_from`): `FirstStart` → `None`; `Handoff` → the handoff comment's summary when its `to` equals the current owner device id and its `epoch` equals the note's `writer-chat-owner-epoch`, else `None`; `ReplacedMissing` → the existing capped replay (`chat_store::replay_seed`).
- The `writer:handoff` comment is parsed out of message text by both twins (`chat-note.ts`, `chat_store.rs`) and carried in the Rust `NoteState` and the TS doc state; it is removed only by the `ChatPort::session_started` write that saves the first `writer-chat-session-id` after `SessionStarted`, and that call clears the `handoff` field and sets `sessionId`/`cliVersion` in the in-memory fold state the next serialize reads (the host `NoteState` and the desktop pane store via the returned `ChatSummary`/state), so the next pane debounced save (`merge_into_existing` takes the incoming body wholesale) writes no comment; `chat_store::bound_note` preserves it (trimming messages around it or refusing). The summary bound (`branch::MAX_SUMMARY_CHARS`, 16,000 chars, made `pub`) covers the whole stored text including the appended `## Notes` list (notes truncated first).
- Drift is prevented by shared fixtures, not by trust: the existing `apps/desktop/tests/fixtures/agent-chat-notes/` gains event-sequence cases (one input JSON per case carrying the `chat`/`chosenModel` facts and optional `sessionStarted` steps, expected `.md` + parsed projection, generated by the TS fold under `WRITER_UPDATE_GOLDEN=1` — spec §3.5) asserted byte-for-byte by both the TS fold tests and `agent/chat_fold_tests.rs`.
- The pane remains the writer for desktop-window chats in phase 1; moving the pane onto the Rust fold is a recorded follow-up.

### 3. Ownership: synced owner + epoch fence, live lease, explicit handoff with a compaction summary

- Chat-note frontmatter gains three synced keys: `writer-chat-owner` (device id), `writer-chat-owner-epoch` (≥ 1, bumped on each change), `writer-chat-owner-at` (UTC ms). Legacy notes are claimed at first open (before any session): compare-and-set in Git, not a distributed lock — two offline devices can both write epoch 1 until sync, then the loser stops on `OwnershipChanged` and the existing Git conflict flow resolves it.
- The lease is **live**: a running `Session` in the owning process plus the epoch fence. No heartbeat/expiry timestamp is written to the note (Git latency, clock skew, commit churn). `chat_store::save_with`/`action_with` take the caller's expected owner/epoch and refuse with `OwnershipChanged` if the note on disk moved on; only `chat_store::claim_if_unowned` and `chat_store::handoff` change owner keys.
- Non-owners are read-only: they read the note from disk/Git and may follow live over control. Ownership changes only through explicit handoff (§4): quiesce the session, run `agent::branch::summarize` (existing prompt, caps, notes list, replay fallback), `chat_store::handoff` writes new owner/epoch, removes `writer-chat-session-id`/`cli-version`, and stores the summary in a one-shot `<!-- writer:handoff {...} -->` body comment; the new owner adopts the exact markdown and seeds its fresh session with the summary (`replay_seed`), then clears the comment once the new session id is saved.
- Same-machine and cross-machine use the same control handoff flow. There is no force-takeover: an unreachable owner's chat stays read-only and recovery is branching a new chat from it with the existing chat branching.

### 4. Control channel: MessagePack typed commands over TLS, desktop outbound, persistent session with server push

- New `src-tauri/src/control/` (Tauri-free), using the existing `ipc::protocol` length-prefixed MessagePack codec (`u32 LE` + named-map `rmpv`, 1 MiB cap refused before allocation) and the typed `Rpc`/`Endpoint`/`Adapted<T>` framework (ADR 2026-12-20), with a new session envelope: `Hello`/`Welcome`, `Call`/`Reply`, `Ask`/`Reply` (host → desktop), `Subscribe`/`Subscribed`/`Event`, `Ping`/`Pong`. It is its own small command table, never the local CLI/IPC registry.
- Transport: TLS (rustls 0.23 aws-lc-rs provider already installed in `src/tls.rs`; `tokio-rustls` direct, in lock already) on `tokio::net::TcpListener`; the desktop opens the connection outward to the host's one published port (default 8443). Host identity is a self-signed certificate generated at first start with `rcgen` (`<data-dir>/control/tls/`, 0600), pinned by the desktop as SHA-256 of the DER. Pairing: `writer serve pair` (run through `docker exec`) prints `hostId`, fingerprint and a one-time code (10 min, single use, stored hashed); the desktop verifies the host fingerprint, sends `pair`, receives a random device token (host stores its SHA-256 hash in `devices.json`; desktop stores the token in the keychain via `features.server.host-tokens`). Every later connection authenticates before any command is answered; wrong tokens/codes get one generic refusal, with per-peer throttling.
- The desktop `server` feature keeps one connection per configured host while the app runs (reconnect backoff, ping), which serves both directions: live follow subscriptions and host-initiated `ownership.request` requests (Matrix `/take`).
- Follow: `follow.subscribe { chat_id, after_seq? }` returns a snapshot from `AgentSessions::snapshot` (the `EventLog` ring of 2,000 events numbered per chat) and then pushes each envelope as the session envelope's `Event { id, seq, event }` frame (spec §4.2); the events are the existing `AgentEvent` schema so the desktop reducer renders them unchanged. A trimmed ring yields `resync` and `chat.read` returns the note markdown. Follow is read-only; no mutating command exists for a follower. Follow requires the host to own the chat.
- Setup/ownership/gateway/secret commands are typed and minimal (`host.info`, `agents.install/update`, `credentials.put/status`, `follow.*`, `chat.read`, `chat.action`, `ownership.take/give/request`, `vault.info`, `gateway.config.get/set`, `gateway.login`, `gateway.pairing.code`, `gateway.status`, `gateway.verification.accept/reject`, `secrets.list/put/delete`, `devices.list/revoke`). Each has its own deadline and panic containment; no path, shell or arbitrary CLI command is reachable over control.
- `chat.action` routes rename/pin/archive/unarchive/delete for a host-owned chat to the owner (the single writer is never bypassed).

### 5. Matrix gateway: built-in `gateway` feature with an internal transport seam and `matrix-sdk`

- `apps/desktop/features/gateway/` (`feature.json` with `"headless": true` — host-only: desktop never starts it even with its switch on and its settings fragment stays out of the desktop schema/UI, kill switch `features.gateway.enabled` default **false**, settings fragment `gateway.*`, contributes no desktop UI). Tauri-free core and Matrix adapter under `features/gateway/rust/`: `core/` (chat↔room mapping, commands, policy, render, host-local state file) and `matrix/` (the only module importing `matrix-sdk`; boundary test). An internal `GatewayTransport` trait is the seam; no cross-feature `gateway.transports` point yet because no second adapter exists.
- Dependency: `matrix-sdk = "0.21.0"` with `e2ee-encryption`, `sqlite`, `bundled-sqlite`, `rustls-aws-lc-rs` (its sqlite store crate `matrix-sdk-sqlite 0.21.0`); Apache-2.0; MSRV 1.96 fits the 1.99.1 toolchain; no system sqlite, no OpenSSL (aws-lc-rs is already in the build through rustls). Cost accepted: large build graph and binary size; `matrix-sdk` is imported only by the gateway feature; if build/size becomes a problem, gate the feature behind a cargo feature for the server image (revisit trigger, not phase 1). Pin the exact version when work starts.
- Bot account: dedicated Matrix account on the user's homeserver, logged in through `gateway.login` (SQLite SDK store under `<data-dir>/gateway/matrix/`, 0700). Encrypted rooms only: the bot refuses to join or send in unencrypted rooms, declines unlisted invites, creates rooms with `m.room.encryption` before inviting, never bridges.
- Allowlist + pairing: `gateway.allowlist` hosts allowed user ids; added by the desktop's one-time `/pair <code>` flow (8 base32 chars, 10 min, single use, SHA-256 + expiry in `<data-dir>/gateway/pairing.json` 0600 — distinct from the 16-char device pairing code in `control/pairing.json`) or direct settings edit. `/pair` attempts are throttled per Matrix sender (counts only, 5/min). Unlisted senders are ignored with no reply (counts only); unlisted invites declined.
- Verified devices: only a verified device of an allowlisted user may chat, run commands, request `/take`, or approve. SAS verification emoji is surfaced on the desktop over control (`gateway.status`), the user compares with the phone and confirms on the phone; the desktop accepts the bot side. Sender device id and verification state come from the SDK; if unavailable, fail closed (phase-0 proof).
- Rooms: one encrypted control room (the bot DM) per allowed user; `/new [project] [agent]` only there creates a new encrypted room named without any chat/note-derived text (Matrix room state is not encrypted), invites the user, binds `room_id ↔ chat_id` in `<data-dir>/gateway/state.json` (host-local, not in the vault) and creates a host-owned chat note. Commands: `/new`, `/chats`, `/open`, `/project`, `/agent`, `/model`, `/stop`, `/take`, `/archive`, `/help` (plus `/pair` in an encrypted DM).
- Output: one message per assistant turn at `turn-finished` (no streaming deltas; typing indicator while running), bounded splitting at paragraph/line boundaries never inside a fence, Changes rendered as text (counts/paths, bounded diff excerpt, "review on desktop" otherwise). Tool rows are not sent.
- Approvals: a permission request is a message with the tool and its arguments; verified reactions `✅`/`❌` decide (first valid wins, timeout `gateway.approval-timeout` default 300 s → Deny). Shell/command tools are enforced at the one shell gate, not by the card: gateway sessions pass a gateway policy in `GateCtx` (`Gateway { command_approvals }`) so `shell_gate::decide` returns `Deny` while `gateway.command-approvals` is off (default false) and `Ask` when on — whatever `agent.permission-mode` says (`auto` and backend auto-approval cannot bypass it), for both backends. Shell commands are never truncated on a card: a command over the card cap — a new gateway constant `APPROVAL_CARD_MAX_CHARS` = 8,000, not an existing Writer constant — is auto-denied with "run it on the desktop"; other over-cap arguments mark the card truncated and accept no approve reaction ("never a secret value" covers Writer-stored secrets only). "Always allow" from chat is not phase 1. Questions post numbered options and take a numbered reply from a verified device (no free text). Secrets never pass through Matrix: the bot tells the user to enter them on the desktop (`secrets.put` over control resolves the host's `SecretRequest`).
- Privacy: never log chat text, message text, titles, arguments, room names or secrets; logs carry counts and classes only. Host disk holds the SDK crypto store and state (host trust boundary documented). Rate limits on turns/approvals.

### 6. Archive mapping, both ways, defined once

- Matrix has no standard room-archive event (client archive is per-account and invisible to the bot). The **chat note's `writer-chat-archived-at` is the source of truth**.
- Archived chat → room: after `ChatAction::Archive` succeeds, the gateway posts one short "Archived." line in the bound room and the bot leaves the room; the binding moves to `archived_rooms`. The gateway reconciles on start and on note changes when the archive happened while the gateway was off.
- `/archive` in a chat room → the same chat archive (on a host-owned chat) then the leave. A user leaving a room is not an archive (bot stays).
- Unarchive + `/open <id>` (or desktop archive action routed to the owner): the chat becomes active and `/open` binds a new encrypted room; the old room stays left.
- Chat delete → the bot posts "Deleted." and leaves; binding removed.

### 7. Self-hosted Docker distribution, desktop-driven setup and agent login forwarding

- Image `ghcr.io/belphemur/writer-server:<version>`: built by a new container job in `.github/workflows/release.yml` from the existing Linux release binary plus `packaging/docker/Dockerfile`; the Linux build job uploads the raw `writer-desktop` binary and its runtime shared libraries as an artifact the container job consumes (`release.mjs collect` uploads only the bundles today; the raw binary is not uploaded). The tag-push workflow (which creates a draft release and publishes nothing) pushes only the version-pinned tag (`<version>`, and `-rc` on a prerelease tag from `prepare`'s `prerelease` output); a separate `release: published` workflow (mirroring `.github/workflows/aur-publish.yml:3-7`, skipping prereleases) pushes `latest`; `docs/releasing.md` gets the image publish section in the same step. Built from the existing Linux release binary plus `packaging/docker/Dockerfile` (Ubuntu 26.04 base matching the documented glibc floor; binary runtime libraries, CA certs, `git`, `git-lfs`, `bubblewrap`, `python3`; two uids: `writer-host` uid 1001 owns 0700 `/data/writer` — config, logs, secrets, control, gateway store — and `/data/vault`, `writer-agent` uid 1000 owns `/data/agents/{claude,opencode,tmp}` with rx on `/data/agents/bin`, and every agent child is spawned as `writer-agent` at the host spawn-identity seams (`Spawner::process`/`FeatureScope::process`, `Spawner::detached`, and `ProcManager::spawn`: Claude's stdio transport, OpenCode's server, `process_run`/`pysandbox` and the agent probes); entrypoint `writer serve --vault /data/vault --data-dir /data/writer --listen 0.0.0.0:8443`; `HEALTHCHECK` `writer serve health`; the release binary is `writer-desktop`, so the Dockerfile installs it and supplies the `writer` name — symlink or copy at `/usr/local/bin/writer`, or argv0 `writer`). Volumes `/data` and `/data/vault`. One port 8443.
- Desktop drives Docker through the existing bounded process runner and `plugin_env::which("docker")` (no Docker client crate): `docker context ls`, `docker run -d --name writer-server --restart unless-stopped -p <bind>:8443:8443 -v <data>:/data -v <vault>:/data/vault <image>`, `docker exec <container> writer serve pair --data-dir /data/writer` for pairing output, `docker logs`/status for failures. Contexts cover remote hosts over SSH without an SSH crate.
- Desktop `server` feature (new built-in feature, `features.server.enabled` default **true**, no settings fragment, contributes the "Server" Settings page, the chat ownership chip/actions and the `agent.remote-chats` provider point contribution): setup steps Docker target → start + pair → agents choice/install/update → logins → optional Matrix gateway setup (login, pairing code, SAS emoji) → done. Host metadata in `<app data>/servers.json` (id, name, address, last seen version); device tokens and certificate pins in the keychain secret `features.server.host-tokens` (the pin is part of host authentication); declared keychain secrets `features.server.claude-token` and `features.server.opencode-auth` hold Writer's forwarded login copies.
- Agents are installed into `/data/agents/bin` at setup/update time through each vendor's official mechanism (`agents.install`/`agents.update`), persist across image upgrades, and keep Writer's existing version checks unchanged (Claude: `VERIFIED_VERSION` 2.1.325 is a warning, no enforced minimum; OpenCode: `contract/VERSION` 2.6.4 hard refusal with `version_issue`). The image ships Writer only.
- Login forwarding (the maintainer's decision: forwarded from the desktop, not typed on the server):
  - Claude Code: desktop runs `claude setup-token` locally (interactive, user-driven), sends the token with `credentials.put { backend: "claude", kind: "oauth-token" }` (value wrapped in the redacted `SecretValue`); host stores it in its file secret store and injects `CLAUDE_CODE_OAUTH_TOKEN` into the Claude child env at spawn through a `CredentialsPort` in the shared launch assembly (`agent/env.rs` gains the injected-vars seam), never in the host process env. Desktop keeps Writer's forwarded copy in keychain secret `features.server.claude-token`.
  - OpenCode: desktop runs `opencode auth export` locally (JSON), sends it with `credentials.put { backend: "opencode", kind: "auth-export" }`; the host stores it and imports it with `opencode auth import` reading stdin (never argv, never a vault file, never logged); its data/config dirs live under `/data/agents/opencode` (owned by `writer-agent`). Desktop keeps Writer's forwarded copy in keychain secret `features.server.opencode-auth`.
  - History handoff can be configured from the desktop over control (`chat.action` routing and `ownership.give/take`); secrets never appear in Matrix, Git, the vault, docker args/env, logs or events.
- Hosted Writer cloud mode is out of scope and parked in [`docs/ideas/cloud-mode.md`](../../docs/ideas/cloud-mode.md).

### 8. Dependencies — the explicit decision

| Crate                                | Version                            | License           | Why                                                                                                                                                                                       | Status                                                                                  |
| ------------------------------------ | ---------------------------------- | ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| `matrix-sdk` (+ `matrix-sdk-sqlite`) | `0.21.0` (exact pin at work start) | Apache-2.0        | Official Rust Matrix SDK with E2EE (`e2ee-encryption`), bundled SQLite (`sqlite`, `bundled-sqlite`), rustls aws-lc-rs (`rustls-aws-lc-rs`). MSRV 1.96, toolchain 1.99.1.                  | Approved by the maintainer 2026-12-22. Only `features/gateway/rust/matrix/` imports it. |
| `tokio-rustls`                       | `0.26`                             | MIT/Apache-2.0    | TLS over tokio for the control listener/client. Already in `Cargo.lock` 0.26.6 via `reqwest`; declaring it directly adds no crate.                                                        | Flagged here; needs the same approval as a direct dependency change.                    |
| tokio `io-util` feature              | same `tokio` 1                     | MIT               | Async read/write helpers for the control session (same crate, feature flag only).                                                                                                         | Flagged here.                                                                           |
| `rcgen`                              | exact pin at work start            | MIT OR Apache-2.0 | Generates the host's self-signed TLS identity at first start (uses rustls's crypto provider). No alternative avoids either a shared baked-in private key or an external `openssl` binary. | Flagged as a new crate; needs explicit go before phase 1 adds it.                       |

No Docker client crate, HTTP server/framework crate, SSH crate or WebSocket crate is added: Docker/agents are invoked as CLIs through `process_run.rs`, and the control channel uses the existing MessagePack codec + typed registry over `tokio`/`rustls`.

## Decision log (DRY > SOLID > KISS)

- **Feature composition root (headless runner):** DRY wins. A host port shared by the desktop and the headless host keeps one registry, one lifecycle, one points implementation and one containment/recovery path. The losing options: windowless Tauri would be KISS today (no refactor) but runs WebKitGTK/GTK and a Tauri event loop in a headless container and splits no logic yet depends on a window; a separate `writer-core` crate would be SOLID at the crate boundary but either duplicates the composition root/registry or forces a workspace split now for a benefit (image size) that is not yet blocking. Revisit the crate split if the Docker image size becomes a problem; the host port survives that split.
- **Chat-note fold on the host:** DRY wins with the constraint that the pane cannot call Rust on every stream delta: the Rust fold is the one writer for headless chats, and the TS twin remains for the pane's live UI state, pinned by shared golden fixtures (the same pattern as `shared/agent-golden/` and the existing chat-note goldens). A JS sidecar would avoid the twin but adds a runtime, a bridge and a second copy of the note format's dependencies; moving the pane to the Rust fold now would touch the entire chat store and is recorded as a follow-up, not needed for a host. Keeping only the pane's writer would fail the host (no notes, no recovery).
- **Ownership keys and the epoch fence:** DRY/SOLID wins (one synced source of truth for the owner, one write lock and one compare-and-set fence in `chat_store`). A device-local lease file or a timed lease in the note would be a second source of truth that drifts across Git and can expire a live owner; optimistic takeover after a timeout would break the 100% single-writer rule (partitioned writer). The cost is explicit handoff needing a live owner; branching covers lost devices.
- **Handoff summary reuses chat branching:** DRY wins (one summarizer, prompt, caps, notes list and fallback, `agent/branch.rs`); only the storage (a one-shot body comment) and the seed trigger (fresh start) are new.
- **Control channel:** DRY wins (existing MessagePack frames + `Rpc`/`Endpoint` types; one protocol for requests, push and host-initiated asks) and SOLID keeps its command table separate from the local IPC/CLI registry (no remote path to local-only commands). HTTP/JSON+WebSocket would be a second wire + server stack and still need pairing/pinning; Matrix as relay couples control to an optional feature with poor ordering and encryption semantics; SSH + local socket is KISS on the trust side (SSH auth) but has no server push (follow and `/take` need it), needs SSH setup and cannot carry the desktop-driven setup to a Docker context cleanly, and it would use the local command registry wholesale (security regression). The path requirements make the control listener's listener code and TLS identity the only new network surface.
- **Live follow via the existing `EventLog` ring:** DRY wins (the same `AgentEvent` schema and reducer; sequence numbers and ring already exist). A separate snapshot/streaming endpoint would duplicate event ordering and the transcript model.
- **Gateway placement:** SOLID wins: core knows no Matrix; a built-in feature keeps it killable. KISS wins over the parked idea's public provider point: no second adapter exists, so an internal `GatewayTransport` trait is the seam; promoting it to a feature point with its first second adapter is a small mechanical change (manifest, registry, tests). Putting it in core would couple core to `matrix-sdk` and remove the kill switch.
- **`matrix-sdk` in the single binary:** DRY/SOLID choose the official SDK and one feature crate; the cost is build time/binary size for every desktop build (the dependency is compiled in because the same binary runs `writer serve`). KISS accepts that over a conditional cargo feature until measured; if size matters, gate the gateway behind a cargo feature enabled by the server image.
- **Archive mapping:** KISS wins with the honest limit that Matrix client-side archive is invisible; a custom room state event would be ignored by clients and creates a second truth; doing nothing would leave archived chats still replying in the room. The chat note stays the single source of truth; the bot leaves on archive and `/open` binds a fresh room.
- **Docker setup:** KISS/SOLID wins by invoking the `docker` CLI through the existing bounded runner (contexts cover remote hosts over SSH), adding no Docker API/SSH crate; the cost is depending on a `docker` binary on the desktop (shown as "Docker not found", like git's CLI setup) and parsing CLI JSON. Building the image from the existing Linux release binary keeps one build and one version (DRY).
- **Agent login forwarding:** SOLID boundary: the desktop runs each agent's own login/export CLI and forwards the result as a secret over the authenticated channel; the host imports/stores it in its own secret store and injects it into the child environment (or OpenCode stdin import). Typing logins on the host would be simpler (no credential RPC) but was rejected by the maintainer for setup UX; baking into the image would leak credentials into an image layer. `rcgen` is flagged because a baked-in TLS key would make certificate pinning meaningless.
- **Hosted cloud:** parked (maintainer decision); no multi-tenant design is attempted here.

## Consequences

- Good: one composition root and feature registry run the desktop app and the headless host; a feature's lifecycle, points and containment behave the same on both.
- Good: the single-writer rule is enforced at the one note write lock with a synced fence; handoff is explicit and lossless (the summary is kept in the note until the new session exists).
- Good: live follow and setup use one typed authenticated channel; no second server stack; the desktop renders followed events with the existing reducer.
- Good: the gateway is an optional, killable built-in feature; with it off the host works with no Matrix code paths active; core and the web never import `matrix-sdk`.
- Bad: touching the feature trait/lifecycle/points signatures is a mechanical cross-cutting refactor of all built-in features (~19 feature glue modules and their tests). It is done once, not per feature.
- Bad: two chat-note folds (Rust and TS) exist until the pane is consolidated; only shared golden fixtures keep them equal. A missed fixture for a new event field can drift.
- Bad: `matrix-sdk` is a large dependency graph and MSRV 1.96 raises Writer's Rust floor for the desktop build as well (toolchain here is 1.99.1). Binary size and build time grow.
- Bad: Linux containers running the Tauri-linked binary need the GTK/WebKit shared libraries (larger image); no display is needed because `writer serve` never starts Tauri.
- Bad: the desktop needs a `docker` CLI on its machine to drive setup; without it setup cannot start a host (manual `docker run` remains possible for servers without a paired desktop).
- Bad: host secrets live in a 0600 file on the host volume (no keychain in the container). The boundary is the uid split (`writer-host` owns 0700 `/data/writer`; agent CLIs and their shells run as `writer-agent` and cannot traverse it), reinforced by a host shell-gate deny on the data dir; the volume itself is the at-rest trust boundary and must be backed up/protected. A 0600 file owned by the agent's uid would not be a boundary. The split protects Writer's stored copies (`secrets.json`, control TLS key/tokens, Matrix store/keys) only: the agent's own provider login (env-injected `CLAUDE_CODE_OAUTH_TOKEN` inherited by its Bash children, OpenCode's auth under `/data/agents/opencode`) is necessarily reachable by the agent process and its shells.
- Bad: an unreachable owner's chat cannot be taken over; users recover by branching a new chat. This is the price of the 100% single-writer guarantee.
- Neutral: Git latency still applies to transcript sync to other devices; live follow and handoff only exist while the control connection exists. Matrix room state is unencrypted, so room names never carry chat titles.

## Implementation Plan

- **Affected paths**:
  - Host abstraction and composition: `apps/desktop/src-tauri/src/features/host.rs` (new), `features/mod.rs`, `features/lifecycle.rs`, `features/points.rs`, `features/scope.rs`, `features/runtime.rs` (new), `feature.json` files of headless features (`headless: true`), `src/lib/features/types.ts` (`FeatureManifest.headless`), `src/lib/settings-schema.ts`, `src/hooks/use-feature-sections.ts`, `src/components/settings-panel/settings-sections.ts`, `apps/desktop/tests/features-contract.test.ts` (desktop schema/sections exclude headless fragments), `features/{agent,git,skills,python}/rust/mod.rs` and their runtime glue, `commands/ipc.rs` (TauriHost), `features/agent/rust/commands/session.rs` (extract Tauri-free start assembly, install `DesktopChats`), `src/ipc/registry.rs`, `src/ipc/host.rs`, `src/ipc/server.rs` (`ServeIpcHost`), `src/cli/mcp.rs`, `src/features/contract_tests.rs`, `src/features/lifecycle_tests.rs`, `src/features/ipc_tests.rs`.
  - Headless host: `apps/desktop/src-tauri/src/serve/` (`mod.rs`, `host.rs`, `cli.rs`, `health.rs`), `src/writer_cli.rs` / `src/cli/mod.rs` (serve mode), `src/main.rs` dispatch, `src/plugin_secrets.rs` + new file `SecretBackend` for the host, `src/logging.rs` (host dir/prefix), `src/logging/tail.rs` (`WATCHABLE_TARGETS`), `src/close.rs` shutdown, `src/plugin_proc.rs`, `src/features/scope.rs`, `src/process_run.rs` (host spawn identity uid/gid at every spawn seam), `src/agent/shell_gate.rs` (host data-dir deny + gateway policy), `src/agent/env.rs` (injected-vars seam), `src/agent/stdio_transport.rs` (child env/launch), `features/opencode/rust/{config.rs,server.rs}` (OpenCode data dirs under `/data/agents/opencode`), `src-tauri/tests/fixtures/fake-claude/` (scripted fake CLI for the `ServeHost` chat test).
  - Ownership and notes: `src/agent/chat_store.rs` (owner keys, `claim_if_unowned`, `handoff`, `adopt_owned_handoff`, expected-epoch saves/actions, handoff comment parse/serialize, bound preserves it), `agent/chat_fold.rs` (new), `agent/chat_fold_tests.rs` (new), `agent/chat_note_writer.rs` (new), `agent/branch.rs` (summary constants, 16k whole-text bound), `agent/ports.rs` (`ChatPort` extension: events/writer hooks; `DesktopChats`), `agent/runner.rs` (fresh-start seed from handoff), `apps/desktop/features/agent/web/lib/chat-note.ts`, `chat-persist.ts`, `chat-from-note.ts`, `session-changes.ts` (owner keys, handoff comment state), `features/agent/rust/commands/chats.rs` (`agent_save_chat` adopts the cleared state), `apps/desktop/tests/fixtures/agent-chat-notes/` (event-sequence cases), plus the Rust/TS tests.
  - Control: `src/control/` (`mod.rs`, `protocol.rs`, `registry.rs`, `server.rs`, `client.rs`, `pairing.rs`, `tls.rs`, `commands.rs`, tests), `src/serve/` wiring, `apps/desktop/features/server/` (new feature: `feature.json` with `contributes.secrets` declarations `features.server.host-tokens`, `features.server.claude-token`, `features.server.opencode-auth`, `settings`, `web/index.ts`, `web/ipc.ts`, `web/bindings.ts`, `web/settings-page.tsx`, `rust/mod.rs`, `rust/commands.rs`, `rust/hosts.rs`, `rust/docker.rs`, `rust/credentials.rs`, `rust/control_client.rs`, tests, `src-tauri/capabilities/features/server.json`), `src-tauri/src/features/mod.rs` mount + registry entry, `src/lib/features/types.ts` + `features/agent` remote-chat contribution point (`agent.remote-chats`), `features/agent/web/` reducer/composer/chats UI (follow/ownership chip, take/move actions), `shared/control-vectors.json` (new).
  - Gateway: `apps/desktop/features/gateway/` (`feature.json`, `settings.schema.json`, `rust/mod.rs`, `rust/core/` (state, commands, policy, render, handoff/archive integration), `rust/matrix/` (transport + SDK adapter), tests), `src-tauri/src/features/mod.rs` mount + registry entry, `Cargo.toml` (`matrix-sdk` with `e2ee-encryption`, `sqlite`, `bundled-sqlite`, `rustls-aws-lc-rs`; `tokio-rustls`; `rcgen`), new boundary tests keeping `matrix-sdk` inside `features/gateway/rust/matrix/`.
  - Docker/release: `packaging/docker/Dockerfile` (new), `.github/workflows/release.yml` (raw `writer-desktop` artifact upload + container job pushing the version tag only), a new `release: published` workflow for `latest`, `docs/releasing.md` (image publish), `SPECs/server-mode-spec.md` (this spec), `docs/ideas/*`, `TODOS.md`, `CHANGELOG.md` (one user-visible line when the user-facing pieces land).
- **Dependencies**: `matrix-sdk = "=0.21.0"` (approved), `matrix-sdk-sqlite` via its sqlite feature; direct `tokio-rustls = "0.26"` (in lock); tokio `io-util`; `rcgen` (exact pin at work start; **needs explicit maintainer go** as a new crate). No other new crates: Docker and agent CLIs are invoked through `process_run.rs` and `plugin_env::which`.
- **Patterns to follow**: one source of truth and registries (`docs/consolidation.md`); built-in feature layout and containment (`writer-feature` skill: `FeatureScope`, `scope.spawn`/`process`/`manage`, `features::guard`, `[features.<id>]` kill switches in `shared/settings.schema.json`, fragments for settings, no secrets in logs/events); typed socket commands (`ipc/registry.rs` `Rpc`/`Adapted`, shared vectors in `shared/`); atomic writes through `vault_ops` and `chat_store`; the one logging pipeline; bounded processes `process_run.rs`; shared Rust/TS fixtures (`shared/agent-golden/`, `apps/desktop/tests/fixtures/agent-chat-notes/`); the git feature's turn points untouched.
- **Patterns to avoid**: a second feature registry or Tauri-free re-implementation of feature startup; `matrix-sdk` outside `features/gateway/rust/matrix/`; a second control wire or JSON control socket; exposing `cli::registry` commands over control; a timed lease in chat frontmatter; takeover of an unreachable owner; copying the branch-summary prompt/caps; storing any credential or chat text in logs/events/settings/vault/docker env; storing Matrix room bindings in the vault; room titles derived from note text; accepting unverified devices or unencrypted rooms; a custom Matrix archive state event expected to be honored by clients.
- **Migration steps** (each a PR; no feature is broken at any commit): 0. Phase-0 `matrix-sdk` spike (spec §9.1) in a throwaway crate/service as the gate before step 5: compile/E2EE/device attribution/SAS; revise the gateway design before step 5 if attribution or SAS verification is unavailable. The headless-host/fold proofs close steps 1–2, the control loopback handoff closes step 3, and Docker health closes step 4.
  1. Feature host port + Tauri-free lifecycle/points (Feature trait split, `Call::for_control`, `ServeIpcHost`; `contract_tests`/`lifecycle_tests`/`ipc_tests` adapted; desktop only, tests green; behavior unchanged) and `writer serve` skeleton with `agent`+`git` on a temp vault.
  2. Ownership keys + `chat_store` fence + handoff + handoff comment lifecycle (both twins, `bound_note`) + `chat_fold`/writer (event-sequence fixtures, both folds) + runner seed rule + desktop `DesktopChats` installed in the shared launch assembly.
  3. `control/` protocol/server/client + pairing + TLS + host secrets store + host logging init/`WATCHABLE_TARGETS` + serve wiring.
  4. `features/server/` setup wizard, host records, credential forwarding (`CredentialsPort` + `agent/env.rs` seam, secret declarations in `features/server/feature.json`), agent install/update; Dockerfile + release workflow image job.
  5. `features/gateway/` (feature, `matrix-sdk`, commands, policy, render, state, pairing file, archive) and the gateway settings/config control commands; host-only manifest semantics (desktop skip, fragment filter, default-off lifecycle cycle test).
  6. Live follow + ownership UI (`agent.remote-chats` point), Take over / Move to server, `chat.action` routing.
- **Configuration**: kill switches `features.server.enabled` (default true) and `features.gateway.enabled` (default false) in `apps/desktop/shared/settings.schema.json`; `gateway.*` fragment keys in `features/gateway/settings.schema.json` (homeserver, bot-user, allowlist, default-project, default-agent, default-model, command-approvals, approval-timeout); host flags `--vault`, `--data-dir`, `--listen`; no host setting for the listener. Host files (all under `<data-dir>` = `/data/writer`, owned by `writer-host` 0700, unreachable by `writer-agent`): `<data-dir>/control/{identity.json,devices.json,pairing.json,tls/{key.pem,cert.pem}}`, `<data-dir>/secrets.json`, `<data-dir>/gateway/{state.json,pairing.json,matrix/}`, `<data-dir>/logs/`. Desktop `<app data>/servers.json` (metadata only) + keychain secrets `features.server.host-tokens` (`{token, pin}` per host), `features.server.claude-token`, `features.server.opencode-auth`.

### Verification

- [ ] `cargo test` passes in `apps/desktop/src-tauri` (including new `chat_fold`, `chat_store` ownership/handoff, `control` protocol/pairing/follow/resync, `serve` tests, host logging/health tests and the host-only registry tests: desktop skips an enabled gateway, the lifecycle cycle test starts/stops gateway with its switch on, `contract_tests.rs` expects the gateway fragment in the registry and absent from `config::settings_schema()`); `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` are clean.
- [ ] `vp check` and `vp test` pass (including the extended `features/agent/tests/agent-chat-note.test.ts`, the TS contract test at `apps/desktop/tests/features-contract.test.ts` asserting `gateway.*` keys are absent from `SETTINGS_SCHEMA` and no gateway Settings section is generated with `features.gateway.enabled` on, and new `server` feature tests); `features/gateway` has a boundary test that fails if `matrix-sdk` is imported outside `rust/matrix/`.
- [ ] The chat-note fixture suite (event-sequence schema in spec §3.5; TS is the only generator under `WRITER_UPDATE_GOLDEN=1`) passes byte-for-byte on both TS (`chat-persist.ts`/`chat-note.ts`) and Rust (`agent/chat_fold.rs`), including a case with the `chat` facts and a `sessionStarted` step that writes the session id, cli version, backend and model, a `turn-changes` case (attached to the last assistant message, marks a write), owner/epoch keys, `written`-lines resolution, session changes, `trimmed`, `extraFrontmatter` and the handoff comment (parse excludes it, a send before `SessionStarted` keeps it, the `SessionStarted` save removes it once and clears the in-memory state so the next pane debounced save and the host writer save write no comment, a reload from disk carries no comment, `bound_note` on a 1 MiB note keeps it); a deliberate one-line change to any named mirror function fails one side.
- [ ] A stale owner's `save_with`/`action_with` returns `OwnershipChanged` and writes nothing; `chat_store::handoff` bumps the epoch exactly once, clears `writer-chat-session-id`/`writer-chat-cli-version` and stores the summary; `adopt_owned_handoff` rejects a wrong owner/epoch; a fresh start on the new owner sends the handoff summary as the seed and the comment is gone after `SessionStarted` is saved — for a host owner and a desktop owner alike (`DesktopChats` port), with per-reason runner tests (`FirstStart` no prefix, `Handoff` summary prefix, `ReplacedMissing` capped replay once); `agent::branch::summarize` replay fallback works when no asker is available; a two-vault legacy claim (both offline, both epoch 1, merged) lets the loser's next write fail `OwnershipChanged` and stop, with the documented Git conflict recovery.
- [ ] Host secret boundary: a `ServeHost` spawn-identity test captures the child uid/gid at each spawn seam (Claude stdio via `ProcManager`, OpenCode's server via `Spawner::process`, `process_run`/pysandbox, probe capture) and asserts uid 1000/gid 1000; in the container `id` and `cat /data/writer/secrets.json` (expect `EACCES`) are checked from an OpenCode chat's Bash, a `run_python` script, a Claude Bash call and an agent probe, and the host's own read succeeds; `shell_gate::decide` on `ServeHost` denies literal and expanded paths into the host data dir even for read-only commands; a sentinel placed only in `secrets.json` never appears in tool results or logs; an injected `CLAUDE_CODE_OAUTH_TOKEN` being visible to a Bash `env` probe is verified as a documented limitation, not claimed blocked.
- [ ] No command or RPC exists that changes ownership without the current owner's participation; handoff with an unreachable owner is refused (Matrix `/take` replies and changes nothing).
- [ ] Control tests: a `Hello` with a wrong token gets `unauthorized` before any command is decoded; the certificate pin is verified from the keychain only (editing `servers.json` alone never changes the accepted pin; pin survives an app-data wipe); an unknown command or field is refused; a declared frame over 1 MiB is refused before allocation; a different pinned certificate is refused; a pairing code works once and expires; an oversized or slow request times out; a host logging test (`logging::init_host` under `<tmp>/logs/writer.<date>.log`, nothing under `$HOME`, `log_tail` accepts `serve`/`agent`/`gateway`/`control`/`git`); a panicking handler answers `internal` without taking the host down; one `Rpc` (e.g. `credentials.status` or `host.info`) is driven through `Adapted<T>` from a `ServeIpcHost` `Call` (`Call::for_control`) and from `TauriHost` with no duplicated command code; follow subscribe returns the snapshot (whose `ownerDeviceId` equals the host's `device.rs` id and the note's `writer-chat-owner`, not `identity.json`'s `hostId`), pushes ordered events, resumes from `after_seq`, and returns `resync` after a trimmed ring; sentinel chat text and secrets placed through chat, control, gateway render and logs never appear in any log line, event payload outside the chat channel, or error string.
- [ ] Gateway tests (fake transport) cover: unlisted sender ignored with no reply; unlisted invite declined; unencrypted room refused; `/new` only in the control room and only from a verified allowed device; `/new` creates an encrypted room, binds it and creates a host-owned chat note; unverified device messages and reactions ignored; approval reactions from a verified device decide once, timeout denies; gateway chats use the host's configured `agent.permission-mode` unchanged (default `manual`, no per-source override); a gateway chat with `agent.permission-mode = auto` and `gateway.command-approvals = false` issuing Bash runs no process and posts no card, with the flag on the card posts and a verified reaction allows; a shell approval over the card cap posts no approvable card (reaction does not resolve) and a truncated non-shell card refuses approve; a wrong `/pair` does not touch `control/pairing.json`, both codes are single-use and expire, a burst of wrong `/pair` codes from one account is throttled per spec §6.3; secret request never accepts a Matrix message value; `/archive` archives the chat and leaves the room once; gateway startup reconcile leaves rooms of chats archived while it was off; splitting never breaks a code fence; changes text bounded; no note title in `m.room.name`/topic.
- [ ] Phase-0 `matrix-sdk` spike (real SDK against a local homeserver, the gate before step 5) demonstrates login, encrypted room create/invite/send/receive, sender device id + verification state, SAS verification emoji surfacing, and refusal of unencrypted rooms; if any of the latter two is unavailable the gateway design is revised before step 5.
- [ ] `writer serve` on `ServeHost` runs one chat with the scripted fake `claude` executable (`src-tauri/tests/fixtures/fake-claude/`, selected through the `agent.binary-path` setting; production code names no test backend, no network or real CLI needed): note written by the Rust fold, one Git commit per turn, session resume/missing-session replay and handoff seeding all pass; `writer serve` starts only enabled headless features.
- [ ] Docker: `docker build` + `docker run` with a temporary vault; `writer serve health` fails before start, exits 0 while running and fails after SIGTERM; `writer --version` works inside the image; a container restart keeps identity, config and installed agents; `docker exec <container> writer serve pair --data-dir /data/writer` prints a code and the serving logs do not contain it; container logs contain no sentinel chat text or secret; `.github/workflows/release.yml` and the `release: published` workflow parse as YAML (`yaml.safe_load`), the container workflow references the uploaded `writer-desktop` artifact name, and no `latest` tag is pushed on a tag event.
- [ ] Desktop setup flow (jsdom/feature tests and one real Docker run): Docker target discovery and container start, pairing with fingerprint verification, agent install/update via the control commands, Claude token/OpenCode export forwarding reach the host secret store and never appear in logs, errors show a reason and "Show logs".
- [ ] `node scripts/check-adr.cjs --dir docs/decisions` prints ok with this ADR indexed (date 2026-12-22, status accepted, ordered last).

## Pros and Cons of the Options

### Headless: 1. Tauri-free `Host` port with one composition root (chosen)

- Good, because one feature registry, lifecycle, points and containment path serves desktop and host; a new feature is written once.
- Good, because `writer serve` needs no display and no Tauri event loop; the same binary CLI/agents/app.
- Bad, because the feature trait/lifecycle/points signatures change across all features (mechanical but broad).

### Headless: 2. Windowless Tauri app

- Good, because no refactor and everything (plugins, timers, state) works as today.
- Bad, because a headless Linux container still links and initializes GTK/WebKit and a Tauri event loop with no window; lifecycle hooks expect windows and safe-mode recovery is app-centric.
- Bad, because `writer serve` as a CLI mode of the desktop app conflicts with Tauri's single-instance/app handle model.

### Headless: 3. Separate `writer-core` crate and `writer-server` binary

- Good, because the server binary would not link Tauri at all (smaller image, cleaner crate boundary).
- Bad, because it moves almost every core module into a new crate now and either duplicates the feature registry/composition root or makes desktop and server share a crate boundary that breaks the built-in-feature layout; the host port is needed either way.

### Persistence: 1. Rust fold pinned by shared goldens (chosen)

- Good, because the headless host writes notes with no pane, no JS runtime and no second interpreter; the fold is pure and testable.
- Bad, because two implementations exist until the pane is consolidated; the shared fixtures are the guard and must cover each new note feature.

### Persistence: 2. TS fold in a sidecar JS runtime

- Good, because there is one fold implementation (the existing TS one).
- Bad, because the container ships Node/Bun/Deno plus the web build; the host calls JS from Rust with a new bridge; the note writer still depends on the web package layout.

### Persistence: 3. Pane only

- Bad, because the host has no pane: host-owned chats would not be saved, not recoverable, not committable; fails the core requirement.

### Ownership: 1. Synced owner + epoch, live lease, explicit handoff, no force-take (chosen)

- Good, because the owner is visible to every device and the host via Git, one write path fences stale writers, and an offline device can never race a takeover.
- Bad, because a lost device's chat needs a new branched chat; handoff requires the current owner to be reachable.

### Ownership: 2. Device-local lease / timed lease in note

- Good, because a crashed owner could expire and be replaced automatically.
- Bad, because a local lease is a second source of truth that conflicts across devices; a synced timed lease churns Git with heartbeats, suffers clock skew, and can expire a live owner that is merely between syncs.

### Ownership: 3. Optimistic takeover after timeout

- Good, because recovery is automatic without the old device.
- Bad, because a partitioned owner still writing produces two writers and a split or conflicted chat note — violates the 100% single-writer rule.

### Control: 1. MessagePack typed RPC over TLS, persistent session, desktop outbound (chosen)

- Good, because it reuses the wire and typed framework, supports requests, server push and host-initiated asks in one stream-oriented connection, works behind NAT/Docker, and adds no HTTP/WS server crate.
- Bad, because it is a new networked session/server with its own pairing, TLS and auth code to review carefully; needs `tokio-rustls`/`rcgen`.

### Control: 2. HTTP/JSON + WebSocket

- Good, because tooling (curl, browsers) and libraries are familiar.
- Bad, because it is a second wire and a second schema layer beside the MessagePack typed registry, needs a new direct server stack (`axum`/`hyper` only in lock), and still needs certificate pinning/pairing.

### Control: 3. Matrix as control relay

- Good, because one encrypted transport carries both human chat and control; no extra port.
- Bad, because control must work with the gateway off/unconfigured; Matrix rooms give no request/response ordering, timeouts or typed reply semantics for setup/handoff; provisioning an instance before a Matrix bot exists is impossible.

### Control: 4. SSH tunnel + existing local `ipc/` socket

- Good, because SSH already handles authentication and encryption and the socket code exists.
- Bad, because it needs an SSH client/server setup outside the app, has no server push (follow and `/take` need it), exposes the whole local CLI/IPC command table to remote callers (security), and cannot drive Docker setup on remote Docker hosts directly.

### Gateway placement: 1. Built-in feature with internal `GatewayTransport` trait + matrix-sdk (chosen)

- Good, because the gateway is killable and contained, core/web never see Matrix, one adapter gets a simple seam, and add/remove/disable leaves the rest of the app untouched.
- Bad, because `matrix-sdk` is compiled into the single binary (build time/size) until/unless gated by a cargo feature.

### Gateway placement: 2. Public `gateway.transports` provider point now

- Good, because a second adapter (Telegram) would be a new feature without touching gateway core.
- Bad, because there is no second adapter: manifest points, contract tests and registry plumbing for a case that does not exist (speculative generality).

### Gateway placement: 3. In core

- Good, because no feature manifest/settings plumbing.
- Bad, because `matrix-sdk` and a network daemon would be unremovable and always compiled/linked; core would own an optional integration.

### Archive mapping: 1. Chat archive is source of truth; bot posts and leaves; `/open` rebinds (chosen)

- Good, because both directions go through one existing action, the note stays the truth across devices/offline, and the bot never needs a non-standard event.
- Bad, because client-side Matrix archive (Element's local archive) is invisible and cannot archive the chat; `/help` and the spec say `/archive` is the way. Unarchiving requires `/open` or the desktop, and the old room is left.

### Archive mapping: 2. Custom Matrix room state event

- Good, because other Writer instances in the room could see it.
- Bad, because standard clients ignore it, it duplicates the chat archive state in Matrix (a second truth), and only Writer's own bot would emit it anyway.

### Archive mapping: 3. No bot action

- Bad, because an archived chat would keep its room active and keep replying; the two directions would disagree.

### Distribution: 1. Self-hosted Docker from the same release binary, desktop-driven setup, login forwarding (chosen)

- Good, because one release binary/version, one setup UI for local and remote Docker hosts, credentials never typed on a server or leak into an image, and no new Docker/SSH client crates.
- Bad, because the image carries GTK/WebKit runtime libraries for the linked binary, requires Docker CLI on the desktop, and host secrets live in a file volume (no keychain).

### Distribution: 2. Manual server install/instructions

- Good, because no desktop Docker code or pairing UI.
- Bad, because setup is error-prone (agent installs, logins, TLS, pairing, vault mount) and contradicts the maintainer's decision that the desktop app drives setup.

### Distribution: 3. Hosted Writer cloud

- Parked (see `docs/ideas/cloud-mode.md`); not designed or built here.

### Distribution: 4. Copy a server binary over SSH and run it (no Docker)

- Good, because no image or registry is involved and any Linux box with the runtime libraries works.
- Bad, because the desktop must manage systemd/processes, dependencies and updates per host; Docker is the chosen self-host packaging and contexts already cover remote hosts.

### Dependencies: 1. matrix-sdk + tokio-rustls + rcgen (chosen)

- Good, because `matrix-sdk` is the official E2EE SDK and the only viable maintained Rust Matrix E2EE client; `rcgen` gives every host its own certificate so pinning means something; `tokio-rustls` is already in the lock graph.
- Bad, because `matrix-sdk` is a substantial transitive graph with an MSRV near the toolchain and `rcgen` is a new crate needing approval; both are flipped/flagged in the dependency section.

### Dependencies: 2. Avoid rcgen (baked-in key or `openssl` CLI)

- Good, because no new crate for certificates.
- Bad, because a baked-in private key makes TLS pinning decorative (anyone with the image can impersonate a host and capture the token inside TLS), and shelling out to `openssl` is not guaranteed on macOS/Linux or minimal hosts.

## More Information

- Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md). Parked predecessor: [`docs/ideas/server-mode.md`](../../docs/ideas/server-mode.md) (parts that changed are noted there). Parked hosted mode: [`docs/ideas/cloud-mode.md`](../../docs/ideas/cloud-mode.md).
- Related ADRs: [2026-12-20 MessagePack typed socket](2026-12-20-move-the-cli-to-app-socket-to-length-prefixed-messagepack-with-one-typed-command-framework.md) (codec and `Rpc`/`Endpoint` framework reused, local endpoint/auth not reused for control); [2026-11-20 features cooperate through owned points](2026-11-20-let-features-cooperate-through-owned-points-optional-services-and-rare-requires.md) and [live start/stop through an owning scope](2026-11-20-start-and-stop-features-live-through-an-owning-scope-with-leak-guardrails.md) (feature lifecycle and scope; extended to the host port); [2026-11-18 sync vaults with a built-in Git feature](2026-11-18-sync-vaults-with-a-built-in-git-feature-rust-merge-and-system-git-transport.md) (host commits through the existing points); [2026-12-01 give Writer's skills to every agent session](2026-12-01-give-writers-skills-to-every-agent-session-through-its-backend-adapter-and-migrate-the-vault-copies-out.md) (host skills bundle); [2026-11-19 serve the Writer CLI as an MCP server](2026-11-19-serve-the-writer-cli-as-an-mcp-server-to-the-agent.md) (in-process tools on the desktop; host reuses its dispatcher Tauri-free); [2026-11-16 always write local error logs](2026-11-16-always-write-local-error-logs.md) (redaction and caps).
- Approved by the maintainer 2026-12-22: self-hosted Docker + `writer serve`, login forwarding from the desktop, live follow, ownership with compaction summary, `/new` control room topology, encrypted-only Matrix with `matrix-sdk` 0.21, hosted cloud parked.
- Flagged for the maintainer before phase 1 adds it: `rcgen` as a new crate; `tokio-rustls` as a direct dependency (already in the lock graph); tokio `io-util` feature.
- Not decided here: Git remote/clone provisioning from the desktop setup, Matrix homeserver test target, whether the pane is later consolidated onto the Rust fold, and the image-size revisit trigger (split `writer-core` if needed).
