---
status: accepted
date: 2026-12-26
decision-makers: Writer maintainers
---

# Give the pairing device room keys before verification, and settle the server's setup defaults

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §5.1, §5.2, §5.4, §6. Amends, and does not replace, [run Writer headless as a self-hosted server with a Matrix gateway and a desktop control channel](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md): its addendum "issue #121 decisions", item 8 (key sharing), gets one exception, and item 3 (host shell policy) is made precise by the shell gate row below: no argv fallback, and a card where the gate cannot tell. Everything else there stands.

## Context and Problem Statement

The Matrix bot shares room keys only with verified devices (`OnlyTrustedDevices`, issue #121 decision 8). A phone that has just sent a valid `/pair` code is not verified yet, so it cannot read what the bot sends next: not the answer, and not the verification that would make it a verified device. Pairing could not be finished from the phone. How does the first device get far enough to be verified, without opening the rooms to any other device?

The round-3 review of the server-mode branch also left several defaults of setup and of the gateway to settle. They are recorded here together, because they are what a person meets when they set up a server.

## Decision Drivers

- Fail closed: a device nobody vouched for reads nothing and runs nothing.
- The homeserver is not trusted with who is who: it assigns device ids.
- Autonomy is the default and approvals are the exception (maintainer, 2026-12-25).
- Use what the user already has; change as little of it as possible.

## Considered Options

1. One exception to the key rule for the device that sent the code, recognised by its ed25519 key (chosen).
2. The same exception, recognised by the device id.
3. Share keys with every device of an allowlisted user until one is verified.
4. No exception: verify first, from the desktop, then pair.

## Decision Outcome

Chosen option 1, a maintainer decision of 2026-12-26.

**Exception: the one device that sent the valid `/pair` code receives room keys before it is verified, recognised by the ed25519 key of that message and never by its device id; commands and approvals still require a verified device.** The exception survives a new login of the bot only for the recorded key, and ends when the user leaves the allowlist or pairs another device. A code from a device whose key is not known does not pair and stays usable.

Also decided on 2026-12-26:

| Decision                                                                                                                                                                                                                                                                                 | By                           |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| First setup copies the desktop's `agent.permission-mode` to the host. It can be changed later, on the gateway page or with `/mode`.                                                                                                                                                      | Maintainer                   |
| On an existing vault folder the container sets the group and group write only. The owner and what everyone else may do stay. The owner is set only on a new, empty volume that still belongs to root.                                                                                    | Maintainer                   |
| The image carries `tzdata` and `tzdata-legacy`, the distribution's standard packages, so "today" is the desktop's day.                                                                                                                                                                   | Maintainer                   |
| Sign out for a server's agent login, the safe-mode state on the server row and the server's Secrets page, which existed on no branch, are built with this round. The answer of 2026-12-26: "Fix the missing pages / feature on the web page."                                            | Maintainer                   |
| How those three look: where they stand, their words and their states.                                                                                                                                                                                                                    | Decided in auto mode, review |
| Bot commands start with `!` as well as `/`, and the bot's replies show `!`, because some clients keep `/` for themselves.                                                                                                                                                                | Decided in auto mode, review |
| Where the shell gate cannot tell what a command touches it asks with a card when command approvals are on. It refuses only a line that names a protected folder or spells the start of its name. Without a working hook a chat refuses to start and says why; there is no argv fallback. | Decided in auto mode, review |
| No image is built for arm64. The image is x86_64 only, and setup says so on an ARM Linux Docker before the pull.                                                                                                                                                                         | Decided in auto mode, review |
| The permission mode can be changed by a bot command (`/mode`), from the control room and by a verified device of an allowlisted user only. No mode lets an unattended chat change `.obsidian` or `.git`.                                                                                 | Decided in auto mode, review |
| Where the host may not look into the agent's home, it asks about an agent's program as the agent's user.                                                                                                                                                                                 | Decided in auto mode, review |
| Writer's own reads and writes of vault files open each folder on the path without following links, so a file the agent swaps for a link cannot reach the host's private files.                                                                                                           | Decided in auto mode, review |
| A secret for the host is typed in the desktop's secret-entry window and goes from there to the host; the Secrets page never holds a value.                                                                                                                                               | Decided in auto mode, review |
| Sign out, removing a secret and removing a server each ask once. Removing a server says how many chats it has not received and takes them back on that one answer.                                                                                                                       | Decided in auto mode, review |

### Consequences

- Good, because pairing can be finished from the phone alone, and one stolen code gives its sender keys but no command and no approval.
- Good, because a homeserver that reassigns a device id gains nothing: the key does not match.
- Bad, because the device that sent the code can read the bot's messages in its rooms before anyone compared the emoji. The code is the factor: single use, 10 minutes, shown on the desktop only.
- Bad, because a user who paired with an earlier build has no recorded key and must pair again after a password login.
- Neutral, because a note the host rewrites belongs to the host's user from then on: saving replaces the file.

## Implementation Plan

- **Affected paths**: `apps/desktop/features/gateway/rust/core/` (pairing, trust record, commands), `apps/desktop/features/gateway/rust/matrix/` (the trust step), `packaging/docker/entrypoint.sh`, `apps/desktop/src-tauri/src/agent/shell_gate.rs`, `apps/desktop/src-tauri/src/open_folder.rs`, `apps/desktop/features/server/`.
- **Dependencies**: none in Cargo or npm; `tzdata` and `tzdata-legacy` in the image.
- **Patterns to follow**: every trust decision reads the recorded key; every vault read goes through `vault_ops` or `open_folder`.
- **Patterns to avoid**: trusting by device id; a second way to share keys; a secret's value in the main window.

### Verification

- [x] A device with the recorded key is trusted again after a new login, another key is not (`features/gateway/rust/core/tests.rs`, with a fake transport).
- [x] No other code reads a vault file by its plain path (`vault_ops::tests::no_other_code_reads_a_vault_file_by_its_plain_path`).
- [x] The Secrets page, Sign out, Remove and the server's line (`features/server/tests/server-feature.test.tsx`, with a fake IPC).
- [ ] A real phone pairs, reads the answer and verifies. No test carries a really decrypted message to the trust step: check before a release.

## Pros and Cons of the Options

### 1. The device that sent the code, by its ed25519 key (chosen)

- Good, because the key comes from the encrypted message itself and is the device's own.
- Bad, because the key must be recorded with the pairing, and an earlier pairing has none.

### 2. By the device id

- Good, because nothing has to be recorded.
- Bad, because the homeserver assigns device ids and could give this one to another device.

### 3. Every device of an allowlisted user until one is verified

- Good, because no special device exists.
- Bad, because a device the homeserver adds to the account would read the rooms.

### 4. Verify first, then pair

- Good, because the key rule keeps no exception.
- Bad, because the bot ignores accounts that are not on the allowlist, so it would have to answer strangers' verification requests.

## More Information

- Not decided here: updating a server from the desktop (`server_update_host` is not built).
- Open, for the maintainer: which projects a secret name added on the server's Secrets page is granted to. The desktop's own Settings grants every project; on the host a grant follows the project that asked and is never widened (spec §6.8). Until it is answered the host refuses such a name.
- Revisit when Matrix clients let a bot verify a device in another way, or when an arm64 Linux binary of Writer is released.
