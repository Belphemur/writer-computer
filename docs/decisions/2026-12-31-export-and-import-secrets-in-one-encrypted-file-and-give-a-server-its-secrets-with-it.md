---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Export and import secrets in one encrypted file, and give a server its secrets with it

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §4.3, §5.4, §6.8, §9.2 Phase 16. It is the whole of phase 16, which starts after phase 15 merges.

**Amends** [run Writer headless as a self-hosted server](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) with one control command, `secrets.import`. **Builds on** [give each secret its own consumers](2026-12-02-give-each-secret-its-own-consumers-and-hand-agent-secrets-to-online-python-runs-by-name.md) (a value is typed only in the secret-entry window) and [keep a server's secrets in `pass`](2026-12-31-keep-a-servers-secrets-in-pass-behind-the-secret-service.md).

**What the maintainer decided (2026-12-31):**

- "Also the desktop should be able to share its secret with the server mode"
- "That should be phase 16 with also the possibility to export and import secrets in desktop (needs to have encryption with AES-SIV with proper crate and force the user to give an encryption password, we can then use this export to give the secret to the server, import always replace value)"
- On the cipher crate: "Crate is approved for AES-SIV, looks for https://docs.rs/aes-siv/latest/aes_siv/"
- To the question "Is the Argon2 crate approved as well?": "yes approved"
- On "Send secrets…" asking for no password, while a file imported into a server asks for its own: "Yes good decision."

Every other choice was made here and is marked **(decided in auto mode, review)** with its alternative. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`, `W/` is `apps/desktop/src/`.

## Context and Problem Statement

Writer keeps all secrets in one document in the system's credential store (`ST/plugin_secrets.rs`). No screen or command gives a value back, so a user who changes computers types every key again. A server has its own store: today the desktop can only answer a name that a chat on the server asked for (`secrets.put`), one value at a time.

How does a user move secrets to another computer or to a server, without a plain copy of them anywhere?

What the code says today:

- **Limits**: at most 256 secrets, 2,048 bytes each, a name of at most 256 bytes, and 64 KiB for the whole document (1,280 bytes on Windows). Every change writes the whole document once (`commit`).
- **Two kinds of name**: the user's and the plugins' secrets, which Settings lists (`list_ids`), and names under `features.`, which belong to a built-in feature and are never listed.
- **What else the document holds**: who may read each secret (`access`), the projects the agent may use it in (`agent_projects`, full folder paths of this computer), and what the user always allowed (`approvals`, `skill_runs`, `shell_rules`, `folder_choices`).
- **Community plugins run in the main window** and could read a field there. That is why a value is typed in a window of its own (`ST/secret_entry.rs`), whose only commands are `info`, `submit` and `cancel`.
- **On a server an imported name would be useless without a grant**: a run is refused a name the agent was not granted (`values_for`), and `secrets.list` does not show it.

## Decision Drivers

- The maintainer's rulings.
- A plain value is never on disk, in the main window, in a log or in an agent's reach.
- One format and one import for both destinations (DRY).
- All or nothing: a bad file or a full store changes nothing.

## Considered Options

1. **One encrypted file; the desktop imports it, and a paired server imports the same file over the control channel (chosen).**
2. The same file, mounted into the container, with its password given at the start.
3. A sharing switch for each secret, which keeps the server's copy up to date.
4. The desktop decrypts, and sends plain values inside the TLS connection.

## Decision Outcome

Chosen option: 1. It is what the maintainer described: the export is the means of giving secrets to the server.

### 1. The two crates, both approved

| Crate                                      | Version (released)    | Licence           | Minimum Rust | Used for                         |
| ------------------------------------------ | --------------------- | ----------------- | ------------ | -------------------------------- |
| [`aes-siv`](https://docs.rs/aes-siv/0.8.0) | `=0.8.0` (2026-08-11) | Apache-2.0 or MIT | 1.85         | Encryption, and the random bytes |
| [`argon2`](https://docs.rs/argon2/0.6.0)   | `=0.6.0` (2026-08-27) | MIT or Apache-2.0 | 1.85         | Password to key                  |

Both are from RustCrypto. Their repositories are not archived and had commits in November and December 2026. OSV lists no advisory for either.

**Audit.** The `aes-siv` page says: "No security audits of this crate have ever been performed, and it has not been thoroughly assessed to ensure its operation is constant-time on common CPU architectures. USE AT YOUR OWN RISK!" The `argon2` page says nothing about an audit. This is accepted: a file is opened by its owner a few times, so nobody can time many decryptions. The crate runs Google's Wycheproof vectors in its own tests, and the probe below matched OpenSSL.

**In the lock file.** `aes`, `ctr`, `aead`, `cipher`, `digest` and `zeroize` are there already through other crates. The probe's lock file has seven names ours has not. Five are built: the two crates, and `cmac`, `dbl` and `blake2` under them. `password-hash` and `phc` are listed only, for a feature that is off. The cipher needs no random-number crate: its default `getrandom` feature gives the salt and the nonce.

**Which type: `Aes256SivAead`** (decided in auto mode, review).

- It takes a **64-byte key** ("512-bit key size (256-bit security)"): half for the authentication, half for the encryption. `Aes128SivAead` takes 32 bytes for 128-bit security. The larger one costs nothing here, as the key is derived.
- The low-level `siv::Aes256Siv` takes a list of up to 126 associated-data headers and leaves the nonce to the caller, as the last one. The AEAD type takes one block of associated data and a 16-byte nonce that cannot be forgotten. One block is enough: the file's header. Both give the same bytes for `[header, nonce]`.
- One difference: with the `zeroize` feature the low-level type wipes its key when dropped. The AEAD wrapper keeps its own copy, which is not wiped. See "Memory" in section 2.

**What SIV gives, and what the nonce adds.** AES-SIV is deterministic: the same key, header and text give the same bytes. A repeated nonce therefore shows only that two files are equal, where AES-GCM would lose its protection. The crate says a nonce "MUST be unique per message", and RFC 5297 asks for at least 128 random bits. Each file gets a new salt, so already a new key. The nonce is a second guard, and it is what the type asks for. The associated data ties the header to the text: a changed header fails like a changed text.

**Password to key: Argon2id**, version 19, **64 MiB, 3 passes, 4 lanes**, a 16-byte random salt, 64 bytes out. This is the second recommended option of [RFC 9106](https://www.rfc-editor.org/rfc/rfc9106.txt), section 4, and is above OWASP's minimum (19 MiB, 2 passes). The first one takes 2 GiB, too much for a small server. Features: `default-features = false`, `alloc`, `zeroize`.

A key function made for passwords is needed because the file can be attacked offline. The `sha2` crate we have would let a graphics card try billions of passwords a second. PBKDF2 needs almost no memory, so the same card attacks it well too. The `pbkdf2` crate is in the lock file through `matrix-sdk`, but it would be a direct dependency as well, and writing it by hand would be our own cryptography.

**Probed (2026-12-31, a throwaway program, Rust 1.101.0, an arm64 Mac; the lanes run one after the other):**

| Question                                                                                | Result                                                                    |
| --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| Time of 64 MiB, 3 passes, 4 lanes                                                       | 69 ms. 256 MiB: 338 ms. 2 GiB with 1 pass: 1.4 s. A server will be slower |
| Encrypting 64 KiB                                                                       | 0.05 ms, 16 bytes longer                                                  |
| A changed byte, header or nonce, a cut file, a wrong password                           | All refused                                                               |
| The same input in a second implementation (Python: reference Argon2, OpenSSL's AES-SIV) | The same key and the same bytes                                           |

### 2. The file

Suggested name: `secrets.writer-secrets`. Text, two lines (decided in auto mode, review; the alternative is a binary layout, which is smaller but cannot be read or sent as text):

```text
{"format":"writer-secrets","version":1,"cipher":"aes-256-siv","kdf":"argon2id","kdfVersion":19,"memoryKib":65536,"passes":3,"lanes":4,"salt":"<base64>","nonce":"<base64>"}
<base64 of the 16-byte tag and the encrypted text>
```

- **The associated data is the first line, byte for byte as it is in the file**, without its line end. Nothing is written again before the check, so two JSON writers can never disagree.
- **The password** is normalized (NFC, with `unicode-normalization`, a dependency we have) inside `seal` and `open`, so an accent typed on another system gives the same key, on a server too.
- **Inside**: `{"secrets":{"<name>":"<value>"}}`, and nothing else.
- **What stays readable**: that it is a Writer export, how the key is made, and the total size. No name and no count.

**What is left out:**

| Left out                                                   | Why                                                                                                                                                                                                           |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `approvals`, `skill_runs`, `shell_rules`, `folder_choices` | They say what the user allowed on this computer, for its folders. A file must never allow anything                                                                                                            |
| `access`, `agent_projects`                                 | A grant is made on the computer where it counts, and the paths mean nothing elsewhere (decided in auto mode, review; alternative: carry "Plugins" and "Agent" and offer them in the preview)                  |
| `features.server.host-tokens`                              | The keys of every paired server. One server must never get those of another                                                                                                                                   |
| Every other `features.` name, such as `features.git.token` | It belongs to a feature with its own setup, and a server has its own Git credential by the maintainer's ruling (decided in auto mode, review; alternative: a feature's manifest marks a secret as exportable) |

**Reading a file.** In this order, each before the next:

1. At most 128 KiB. A full store makes about 88 KB.
2. A first line of at most 1 KiB, with the known fields only. Another `format`: "This is not a Writer export". A newer `version`: "Made by a newer Writer".
3. **Cost within limits, before the key is derived**: at most 256 MiB, 10 passes, 4 lanes. The header is not verified yet, so a made-up file could otherwise ask a server for gigabytes. Each process derives one key at a time.
4. Decryption. A wrong password and a damaged file cannot be told apart. Both say **"Wrong password or damaged file"**.
5. Every name and value against the store's own limits, and no name under `features.`. A failure here is the same error: Writer never writes such a file.

**All or nothing.** `PluginSecrets` gets one method that builds the next document and commits it once. A full store, a locked keychain or one bad entry leaves everything as it was.

**The plain text never touches the disk.** The file is encrypted in memory. Only then is it written, with the existing atomic write, mode 0600.

**Memory** (decided in auto mode, review). The password and the values are dropped after use but not wiped. The store itself keeps every value in memory while Writer runs, so wiping one copy would protect nothing. The `zeroize` features of the two crates are on. Using `zeroize` in our own code would be a third direct crate and is not proposed.

### 3. On the desktop

**Where.** Settings > Secrets, under the list: **Export…** and **Import…**. Each opens the secret-entry window. The main window never sees the password, the file's path or a value.

**Export:**

1. The names with checkboxes, **all ticked** (decided in auto mode, review; the alternative is always everything, with no list).
2. **Password** and **Repeat password**. At least 12 characters, with no other rule (decided in auto mode, review; the alternative is any password that is not empty, the ruling's minimum and the easier one to type). One line: "Writer cannot recover it."
3. **Export** asks where to save, through the system's dialog, then writes the file. Cancelling that dialog keeps the window as it was.

The entry window empties the clipboard after a paste. Here it does so only after the second field, or a password from a password manager could not be pasted twice.

**Import:**

1. **Choose file…** and **Password**, then **Continue**.
2. The preview: "Replaces 3" and "Adds 2", with the names. One line when something is added: "New secrets start with no access."
3. **Import**. When something is replaced, the native confirmation asks "Replace the values of 3 secrets?". A plugin can neither see nor press it. When everything is new there is nothing to confirm.

**An imported value always replaces the one of the same name.** There is no "keep mine" and no choice for each name. What is new and what is replaced is worked out again when the user says yes. A replaced secret keeps its grants, as with Replace today. A new one starts with none, like one added by hand (decided in auto mode, review). The cost: on a new computer the user turns on Plugins or Agent for each secret, and confirms each. The better experience would be to carry who may read each secret and offer it once in the preview. It is left as a question, because then a file would allow something.

**Pending states**, by the [dialog rules](../../.agents/skills/writer-dialogs/SKILL.md): one window for each opener, a second click does nothing, "Checking…" and "Importing…" end on every path. Cancel and Escape close the window at once. A write that has begun is not undone, and Settings hears how it ended.

**File dialogs are opened by Rust**, not through `pickPath` and `pickSavePath` (decided in auto mode, review). Those run in a page, and the path would pass through it. The entry window has at most one open: while it is there, a second click does nothing.

**Secrets in use.** A run reads its values when it starts. One that is running keeps the old value, the next one gets the new one, and no chat is restarted. "For this chat" and a trusted skill are tied to names, so they stay and the next run uses the new value. The plugin host reads again what it may see, as after every change in Settings.

### 4. On a server

**An import always replaces here too**: a value on the server gives way to the one in the file, whichever is newer.

**The command.** `secrets.import { file, password, apply }` answers `{ added, replaced, skipped }`: names, never a value. With `apply: false` it changes nothing, and is the preview. The password uses `SecretWire`, which prints as `<redacted>`. The time limit is 30 seconds, as a small server derives a key more slowly than the default 10 seconds may allow.

**Settings > Server > (server) > Secrets** gets two buttons, both in the secret-entry window:

- **Send secrets…**: choose names of this computer, see what is replaced, send. **No password is asked.** The export is made in memory and no file is written. Only names that the agent may use can be ticked, and those granted to Agent here are ticked already (decided in auto mode, review; alternative: none ticked).
- **Import file…**: an export made before, and that file's password.

**Why "Send secrets…" asks for none (confirmed by the maintainer, 2026-12-31).** The password guards a file that somebody may find later. Here there is no file: the export and its key travel together over the pinned TLS connection, which protects both, and the server must open it anyway. A typed password would protect nothing. So the desktop makes 32 random bytes for each send, uses them, as base64, where the password goes (`seal`, and `password` of `secrets.import`), and forgets them (this way of making the key: decided in auto mode, review; alternative: a second import path without a key). They come from the `getrandom` of the cipher crate, like the salt. The gain is one format and one import. The user is never shown them, and nothing is stored.

**Who may use an imported secret there: the agent, in every project** (decided in auto mode, review).

- The server's agent is the only reader on a server. Without a grant the secret would be stored and out of reach, and a server has no screen to grant it.
- The confirmation says it: "Send 4 secrets to Home server? Its agent can use them in every project. 2 are replaced."
- A Python run that uses a secret still shows its card.
- A name the agent already has for some projects keeps them. Nothing is widened.
- A name that is stored but not granted to the agent is treated as new: every project.
- A chat that waits for a name adds its project only to a name that keeps a list. With every project there is nothing to add.
- This is the open question of spec §6.8, "which projects is an added name granted to". The alternative is that the user picks projects. The maintainer's answer settles both, and the "Add" button that waits for it (`ADDING_A_NAME_IS_DECIDED` in `F/server/web/components/host-secrets.tsx`).

**Names the agent cannot use** (`my-plugin-key`, a value under 8 bytes) are listed as "Skipped" in the preview and not stored (decided in auto mode, review; alternative: refuse the file, which would refuse most full backups).

**A chat that waits for one of the names goes on**, as after `secrets.put`: its request is answered once the write is done.

**The store.** The command writes through `PluginSecrets`, so with phase 15 the values are in `pass` and no code here knows it. An older server answers `unknown_command`, and the desktop says "Update the server first."

**What can never export or import.** There is no `writer` command, no MCP tool, no command on the local socket and no Matrix command for it. An agent, a skill, a plugin or a room cannot start one. An export exists only as a user's action in a desktop window, and `secrets.import` only on the control channel of a paired device. No command returns a value from a server.

**The other ways.**

- _A mounted file with its password at the start_ is not built. The password would be in the container's settings, the problem phase 15 had to work around for `pass`. Since an import always replaces, each restart would also put old values back over newer ones.
- _A sharing switch for each secret_, the earlier idea, is outside this phase. The ruling makes the export the means. The maintainer did not reject the switch: it can come later, over the same command.

**A note for phase 15.** Its secrets decision leaves a sealed document for later because it "needs a cipher crate as a direct dependency". With this phase that crate is there. The key only root can read is still to be built, and whether to do it is still the maintainer's to say.

### Non-goals

- No export from a server, and no way back to the desktop.
- No sync, no automatic sending, no scheduled backup.
- No import of other formats, no recovery of a lost password, no change of a file's password.
- No export of logins of agents' providers, of Git tokens or of paired servers.

### Consequences

- Good, because a new computer or server is set up in one step.
- Good, because both destinations read one format with one function, and all cryptography is in one Rust module.
- Good, because a file from somebody else can add or replace values but can never allow anything on a desktop.
- Bad, because an exported file can be attacked offline for as long as a copy exists. Its password is the only guard.
- Bad, because the cipher crate was never audited.
- Bad, because a server gets a grant for every project in one step, wider than what a card gives.
- Neutral, because seven entries are added to the lock file, five of them built.

## Implementation Plan

Branch `feat/phase-16-secrets-export` from the default branch, after phase 15 has merged. Two lanes, one after the other: lane 2 uses the module and the window of lane 1.

**Lane 1: the format, export and import on the desktop**

- `ST/secret_export.rs` (new, Tauri-free): `seal`, `open`, the limits and the errors. The only file that names `aes_siv` or `argon2`, with a boundary test. `Debug` of anything that holds a value or a password is redacted.
- `ST/plugin_secrets.rs`: read the values of chosen listed names; `import` (one commit) and its plan (names added and replaced).
- `ST/secret_entry.rs`, `ST/commands/secret_entry.rs`, `ST/commands/secret_entry_manifest.rs`, `capabilities/secret-entry.json`: two more purposes, export and import, over one `Destination` trait (`preview`, `apply`), with this computer as its first implementation; the commands `export`, `choose_file`, `preview` and `import`. Rust opens the file dialogs, so no path goes through a page.
- `ST/secret_confirm.rs`: the confirmation. `ST/commands/plugins.rs`: the two commands that open the window; they take no path, name, password or value.
- `W/secret-entry/`: the two forms, chosen by what `info` says. `W/components/settings-panel/secrets-section.tsx`, `W/lib/secrets-client.ts`, `W/stores/secrets-store.ts`: the buttons. `entered()` already refreshes the plugin host.
- `apps/desktop/shared/secret-export-vectors.json` (new). `SPECs/settings-sidebar-spec.md`, "Secrets section".

**Lane 2: the server**

- `ST/control/commands.rs`: `secrets.import` on `ST/secret_export.rs` and the import method, with the agent's grant and the waiting chats in the same commit.
- `F/server/rust/commands.rs`: the second `Destination`, bound to the server's address and certificate when the window opens, like `secret_for_host`. `F/server/web/components/host-secrets.tsx`: the two buttons.
- `SPECs/server-mode-spec.md` §4.3, §5.4, §6.8.

**Dependencies** (`apps/desktop/src-tauri/Cargo.toml`), and no other:

```toml
aes-siv = { version = "=0.8.0", features = ["zeroize"] }
argon2 = { version = "=0.6.0", default-features = false, features = ["alloc", "zeroize"] }
```

**Patterns to follow:** `Purpose::Server` in `ST/secret_entry.rs` (a value that goes to a server); `put_with` in `ST/plugin_secrets.rs` (change the next state, commit once); `SecretsPutArgs` (a redacted argument).

**Patterns to avoid:** any cryptography in TypeScript; a loop of `user_set`; deriving a key before the limits are checked; a password or path in the main window; an error that says which of password and file is wrong; `decrypt_in_place`. Version 0.8.0 does not wipe that buffer after a failure (the fix, [#897](https://github.com/RustCrypto/AEADs/pull/897), came later), while `decrypt` returns no text at all.

### Verification

No test reaches a real keychain, a real server or the network. The store is `MemoryBackend` or `Flaky`, the dialog a fake `Confirm`, the server a control connection on loopback.

- [ ] Known answers in `shared/secret-export-vectors.json`, checked by Rust: whole files with a fixed salt and nonce, and the raw vector below. There is no TypeScript twin, and a test finds no cryptography in `W/secret-entry/`.
- [ ] Round trips: one secret; 256 secrets; a value of 2,048 bytes; a full 64 KiB document; names and values with quotes, line breaks and emoji; a password with an accent, composed and decomposed.
- [ ] Two exports of the same secrets with the same password share neither salt, nonce nor second line.
- [ ] A wrong password, a file cut at every length, one changed bit at each place of the header and of the text, and swapped headers of two files: the one error, and the document is byte for byte what it was.
- [ ] A header asking for 2 GiB, 1,000 passes or 0 lanes is refused before a key is derived (a counter in the test).
- [ ] A file made by hand with a `features.` name, a value of 2,049 bytes or 257 secrets is refused and nothing is written.
- [ ] Import replaces every existing name, adds the others, keeps the grants of the replaced ones and gives the new ones none, in **one** write (`Flaky` counts). A failing or full store changes nothing.
- [ ] "Send secrets…" asks for no password, makes new key material for each send, and leaves neither it nor the export on disk, in a log or in a page.
- [ ] No export to a file without a password, with two different ones, or with 11 characters, also when the command is called directly. An export never holds a `features.` name, a project path, a rule or an approval.
- [ ] A second click while a file dialog is open opens no second one, and cancelling it keeps the form.
- [ ] A declined confirmation, Escape in each step, a second click, and a secret deleted between the preview and the yes.
- [ ] A marker value is in no file of the chosen folder, the app's data folder or the logs after an export and an import. The export has mode 0600.
- [ ] The tests that pin today's surface are extended, not removed: `the_entry_window_has_its_own_capability_with_only_the_commands_it_needs`, `no_other_capability_grants_the_entry_commands_or_covers_its_windows`, `no_command_of_the_main_window_carries_a_value_except_the_composers_hand_over`, `the_info_the_window_is_sent_has_exactly_the_fields_of_its_typescript_type`.
- [ ] Over a fake control connection: `apply: false` writes nothing; `apply: true` grants the agent every project for a new name and for one stored without a grant, and keeps the projects of an old one, with a waiting chat's added; a waiting chat goes on; skipped names are named; a wrong password is `invalid_args`; no value or password is in a reply, a log or a `Debug`.
- [ ] No `writer` command, MCP tool, socket command or gateway command names the import or the export (a test over the registries).
- [ ] In a real window (the maintainer): export, import on a second computer, send to a real server, and an agent run there that uses the secret.

**First known answer.** Password `probe password`, salt 16 bytes `07`, nonce 16 bytes `09`, associated data `header`, text `plaintext`, 64 MiB, 3 passes, 4 lanes:

```text
key  682dae0f53d644e03429e3e69955599e4fd113f952b70ab400032024eaf590747d8005a8fddd2f6c5ca99789d0dc718e0131ba9bf11eb84965989469ae8b5d29
out  8541a5c49de77903939f51a84d47fcfd41adaedc9d7d1e0d4c
```

## Pros and Cons of the Options

### 1. One encrypted file for both (chosen)

- Good, because it is also a backup, and works between computers with no server.
- Good, because the server checks the file itself, with the code the desktop uses.
- Bad, because a server is brought up to date by hand after a key changes.
- Bad, because with "Import file…" the server learns that file's password, which a user may have used elsewhere. "Send secrets…" has none.

### 2. A file mounted at the start

- Good, because a server can be set up by a script with no desktop.
- Bad, because the password sits beside the container's settings, and each restart puts old values back.

### 3. A sharing switch for each secret

- Good, because a changed key reaches the server by itself.
- Bad, because it needs a record of what each server has, retries for a server that is away, and a rule for a value changed on both sides.
- Bad, because it does nothing for a second computer.

### 4. Plain values inside TLS

- Good, because it needs no key at all, and is nearly `secrets.put` many times.
- Bad, because it is a second import path beside the file's, and the ruling asks for the export.

## More Information

**For the maintainer to answer:**

1. May the server's agent use an imported secret in every project? It also settles "Add" on the server's Secrets page.
2. Is a selection right for an export, with all ticked, or always everything?
3. Should a secret created on a server come back to the desktop? Not built: no command returns a value from a server today, and this would be the first.
4. Are 12 characters the right minimum?
5. Should an export carry who may read each secret (Plugins, Agent), offered once in the import's preview?

**Answered, 2026-12-31:** "Send secrets…" asks for no password; a file imported into a server asks for that file's. The maintainer: "Yes good decision." Section 4 was changed to say so. Before, it asked for a password on every export and left this as a question.

**Sources**, read on 2026-12-31: the documentation of [`aes_siv`](https://docs.rs/aes-siv/latest/aes_siv/) and its [`siv` module](https://docs.rs/aes-siv/latest/aes_siv/siv/index.html), the published source of `aes-siv` 0.8.0 and `argon2` 0.6.0, crates.io, [RFC 5297](https://www.rfc-editor.org/rfc/rfc5297.txt), [RFC 9106](https://www.rfc-editor.org/rfc/rfc9106.txt), [OWASP's password storage page](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html) and [OSV](https://osv.dev).

**Revisit** when either crate gets an advisory or an audit, or when a sharing switch is asked for.

- **2026-12-31, as built (lane 2; decided in auto mode, review).** `secrets.import` also takes `agreed` and answers `readers` and `applied`: they carry what the person was shown, so the server can refuse and answer the new plan. They cover every stored name, as hashes, so no folder name of the server reaches the desktop; a name shown as replaced or skipped that would now be new for every project is shown again. The command is in `control/secrets_import.rs` and the destination in `features/server/rust/secret_send.rs`, not in the two `commands.rs`; the window has one more command, `preview_send`.
- **2026-12-31, when the values leave (decided in auto mode, review).** The plan is asked for with the same format and command, each value replaced by a made-up one that the agent's rule takes or refuses as it does the real one. The real values, or the file and its password, leave once, after the yes. The question names the server and its address, and says that replaced secrets keep their project limits.
- **2027-01-01, what the agent may use on a server is confirmed (ruled by the maintainer).** "Secret is global as it is today for the server mode." It answers question 1 above: a server's secrets are not scoped by the desktop's projects. Nothing was changed: a new secret is for every project of the server, and one that is replaced keeps the projects it was kept to there, and gains those of the chats that wait for it.
