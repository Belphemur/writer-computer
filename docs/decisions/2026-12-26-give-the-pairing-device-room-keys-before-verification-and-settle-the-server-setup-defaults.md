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
- [x] No other code uses a vault file by its plain path (`path_inventory_tests.rs`: `every_use_of_a_file_by_its_plain_path_is_listed_with_its_reason`, `every_look_at_a_plain_path_is_listed_with_its_reason`, and `the_inventory_sees_every_kind_of_use`).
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

### Answered by the maintainer (2026-12-27)

- **A chat deleted on a host from the desktop goes to `.writer/trash`,** like every other delete there (entry 2 below). A host removes nothing for good.
- **A stopped steer held only in memory is accepted** (entry 6 below): quitting Writer loses it, as it loses a draft.
- **Turning the agent feature off keeps unsent texts, stopped steers and composer drafts.** They wait in memory and are in the composer when the feature is on again and the chat is back in a tab. A new chat that has only a draft comes back as a tab. Quitting Writer while the feature is off loses them.

### Decided in auto mode, review (2026-12-27)

Decided while the maintainer was away. Except for what is answered above, none of these is the maintainer's word yet; each has a "Review:" line in [`TODOS.md`](../../TODOS.md), Up Next.

1. **The user's settings files.** On the desktop a link of `.writer/*`, `.obsidian/app.json` and `types.json`, Iconize's `data.json`, `.gitignore`, `.gitattributes` or the LFS store may lead out of the vault: it is read and written there and stays a link. On a host it is refused. A settings file that is there and cannot be read is an error, never the defaults: the last known settings stay, nothing is written over it, and it never turns note stamps on.
   - Why: on a desktop there is one user, who may keep settings in a dotfiles folder; on a host the agent can have made the link. Defaults in place of an unreadable file would overwrite what the user chose.
   - Cost: a vault with outside links behaves differently on a host, and one damaged file stops the settings that need it until it is repaired.
2. **What a host deletes goes to `.writer/trash`.** The entry is renamed to `.writer/trash/<time>-<id>/<name>` in the vault, ignored by Git. A vault with no `.writer` folder gets an error and keeps the file.
   - Why: the system's trash takes a path, which the agent can swap for a link; a rename inside opened folders cannot be led away.
   - Cost: Writer never empties it, so it grows until the user does.
   - A chat deleted on the host was the exception, removed for good, until the maintainer's answer above.
3. **On a host a repository's own config is not trusted, a linked `.git` is refused, and Writer writes to no repository.**
   - Why: the agent can write `.git`, and Git's config names programs to run, which would then run as the host's user.
   - Cost: the Git commit per turn that [the ADR of 2026-12-22](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) expects on a host is deferred. A host's work is in the notes and has no history of its own until the `git` feature can run there, for example with Git run as the agent's user.
4. **A feature without `"host": true` serves no CLI command and no MCP tool on a host.**
   - Why: a command of a feature that never started there runs without its settings, its containment and its state.
   - Cost: agents on a host have no `run_python`, skills, charts, Bases, tasks, lint or Git tools until each feature is made ready for a host.
5. **A chat's note is "gone" only when the vault was read.** While the vault is missing, empty or unreadable nothing is announced, left or dropped. A vault with nothing but hidden folders is told from an unmounted disk by its folder's identity (inode and creation time), kept in `vaults-seen.json` in Writer's data folder.
   - Why: an unplugged disk looked like every chat being deleted, and the bot left their rooms.
   - Cost: where the file system keeps no creation time, the identity holds until Writer restarts; after that a deletion in a vault with nothing visible in it is not announced.
6. **A steered message the user stopped keeps its text.** It stays on its card with Retry, and is back in the composer when the tab closes or the chat moves. A message that was not sent for any other reason (its tab closed, its note went missing) stays in the chat note, marked not sent.
   - Why: it is text the user typed.
   - Cost: a stopped one is in memory only, like a draft, so quitting Writer loses it.
7. **The secret-entry window that is cancelled during a save closes at once, and the window that opened it is told what really happened.**
   - Why: a value cannot be called back once it is on its way, so "cancelled" would be a guess.
   - Cost: a notice can come after a Cancel, and a server that did not answer in time is told as "may have been saved".
8. **Stop ends a start in every phase,** and is no error ("Stopped by you."). A stopped setup removes its container. Remove and Forget stay refused until the start is over.
   - Why: a start can take 15 minutes, and nothing else could end it.
   - Cost: a setup that was stopped has to be started from the beginning.
9. **The secret-entry window for a server is bound to the host id, the address and the certificate pin it was opened for.** A value goes there or nowhere. Replacing a known server's pin or host id asks in a native dialog first.
   - Why: a value typed for one server must not reach another that took its place.
   - Cost: a server that was set up again needs one confirmation, and an open window has to be opened again.
10. **The app itself asks before a server is removed or forgotten, in a native dialog, and two servers never share a name.** No command takes a server's record from a page: only a setup or a pairing stores one.
    - Why: a page or a plugin could otherwise remove a server, and store its own under the name the user knows. The question names the server, so the name has to say which one it is.
    - Cost: one native dialog for each removal. A name stays taken by a server that is gone until its entry is removed, also for a setup that would use the same container.
11. **A container is a server's own only when its label says so.** Each setup puts its id on the container as `computer.writer.setup` and in the server's record; Start, Stop, Remove and the clean-up of a failed setup compare the two. A container has one record.
    - Why: every setup uses the same container name and, by default, the same volumes, so removing an old entry could delete the server that came after it, with the notes in its vault.
    - Cost: a container made before there was a label (development builds only) has to be removed by hand, and Remove takes only its entry. When the container is gone, its volumes are kept (entry 13).
12. **A host reads no Git config of its machine** (system, global or from the environment), as it trusts none of the repository's (entry 3).
    - Why: that config can name programs to run and files to include, and on a host nobody chose it for Writer.
    - Cost: settings made there for Git, such as an identity, an ignore file or a credential helper, have no effect on what Writer reads.
13. **Without its own container, a server's volumes are never deleted.** Remove then takes the entry only and names the volumes, to be deleted with Docker. While the server's own container is there, Delete volumes deletes the volumes the question names, also one that was there before the setup.
    - Why: only the container shows that the volumes are still this server's.
    - Taken back on 2026-12-27: for a short time a setup also put its id on the volumes it made, and a Remove without the container deleted the volumes with that label. A volume's label says who made it, not who uses it now. A later setup that reuses `writer-vault` finds the first one's label on it, so the first server's old entry could have deleted the notes of the second.
    - Cost: when a volume could not be deleted, the next Remove leaves it, with the notes or logins in it, and the user deletes it with Docker.
