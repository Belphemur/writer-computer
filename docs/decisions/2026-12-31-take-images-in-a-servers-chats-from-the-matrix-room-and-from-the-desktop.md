---
status: accepted
date: 2026-12-31
decision-makers: Writer maintainers
---

# Take images in a server's chats from the Matrix room and from the desktop

Spec: [`SPECs/server-mode-spec.md`](../../SPECs/server-mode-spec.md) §3.4, §4.3, §4.4, §6.6, §9.2 Phase 17, and [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) (images in a chat). It is the whole of phase 17.

**Amends** [run Writer headless as a self-hosted server](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) in one point: a followed chat is no longer read-only, see section 6. The server stays the only writer of its chats. **Takes over** the inbound half of [the parked gateway attachments idea](../ideas/gateway-attachments.md). The outbound half stays parked.

**What the maintainer decided (2026-12-31):** "Also phase 17, server mode in gateway or remote chat should be able to receive and parse images (model dependent on this), we should add an /adr-skill for it and add it to the phase skill"

Every other choice was made here and is marked **(decided in auto mode, review)** with its alternative. Paths: `ST/` is `apps/desktop/src-tauri/src/`, `F/` is `apps/desktop/features/`, `G/` is `F/gateway/rust/`, `W/` is `apps/desktop/src/`. "The room" is a chat's Matrix room. "The pane" is the desktop's agent pane. Line numbers are those of `0b9f66b4` and will move with phases 15 and 16.

## Context and Problem Statement

On the desktop a user puts an image in the composer and the model sees it. A chat on a server cannot do that, from either side:

- **From the room**, a picture is answered with "Only text messages work here." (`G/core/engine.rs:3186-3202`). The adapter drops its content (`G/matrix/matrix_transport.rs:826-840`).
- **From the desktop**, a chat that lives on a server cannot be written to at all. The composer says "Follow only — Take over to reply" (`F/agent/web/components/composer.tsx:93`), the spec says "Follow is strictly read-only" (§4.4), and no control command sends a message (§6.10).

So the ruling's "remote chat" half needs something larger than images: **a way to send a message from the desktop to a chat on the server**.

How does a picture reach a server's chat from both sides, and what happens when the model cannot read it?

What the code says today:

| Fact                                                                                                                                                                         | Where                                                                                                                                   |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| One attachment path exists, free of Tauri: a file is saved with `save_bytes`, named by `ContextRef::Image` or `Document`, checked and read by `load_parts`                   | `ST/agent/files.rs:151`, `:204`, `:220`                                                                                                 |
| Every send, queued line and steer goes through one function, which calls `load_parts`                                                                                        | `ST/agent/session.rs:1485-1523`                                                                                                         |
| Both backends already put the file in the message: Claude as an `image` or `document` block, OpenCode as a `data:` URI. A message queued during a turn carries its files too | `ST/agent/claude_stream.rs:1091-1107`, `F/opencode/rust/transport.rs:513-523`, `ST/agent/runner.rs:3548-3555`                           |
| **The host drops attachments**: its send takes a text and passes an empty context in four places                                                                             | `ST/agent/host_chats.rs:378`, `:433`, `:446`, `:476`, `:507`                                                                            |
| The lines that tell the model "(image, also attached to this message)" are built in TypeScript only                                                                          | `F/agent/web/lib/context-text.ts:184-196`                                                                                               |
| The Rust fold already writes `images` in the chat note, and the embeds                                                                                                       | `ST/agent/chat_fold.rs:1122-1143`, `:2679`                                                                                              |
| OpenCode's API says whether a model reads images and PDFs; Writer reads it and drops it before the shared model list. Claude's list says nothing about images                | `F/opencode/rust/models.rs:125-128`, `F/opencode/rust/driver.rs:209-216`, `ST/agent/backend.rs:37-48`, `ST/agent/claude_stream.rs:1465` |
| Deleting a chat deletes its note and leaves its files. One `assets` folder is shared by the chats of a folder, and Git syncs it                                              | `ST/agent/chat_store.rs:3519-3527`, `ST/git/ignore.rs:17-20`                                                                            |
| A control frame is at most 4 MiB, checked before the device is authenticated                                                                                                 | `ST/control/mod.rs:21`                                                                                                                  |
| The Matrix SDK downloads and decrypts a whole file into memory, with no size limit and no timeout of its own. It reports progress, so a download can be dropped halfway      | `matrix-sdk` 0.21.0, `media.rs:421`, `:872-903`, `:986-990`                                                                             |
| The `image` crate (0.25, PNG, JPEG and WebP) is a direct dependency that no code of ours calls                                                                               | `ST/../Cargo.toml:33`                                                                                                                   |

What Claude's API accepts ([vision page](https://platform.claude.com/docs/en/build-with-claude/vision), read 2026-12-31): JPEG, PNG, GIF and WebP; 10 MB per image as base64, so about 7.5 MB of file; 8,000 pixels a side; and **3,000 pixels a side once a request holds more than 20 images**. A request holds the whole conversation, so a long chat with phone photos (4,032 pixels) would reach that limit and then fail on every turn. Claude itself makes anything over 2,576 pixels smaller before reading it.

## Decision Drivers

- The maintainer's ruling: both doors, and it depends on the model.
- A server chat behaves like a desktop chat.
- One attachment path for both backends and all doors (DRY).
- A picture that does not reach the model is said, never lost in silence.
- No new dependency.

## Considered Options

1. **Both doors hand the bytes to the desktop's attachment path; the desktop may write to a followed chat (chosen).**
2. Save the picture in the vault and give the agent its path in the text. It opens it with its own read tool.
3. The gateway only. A followed chat stays read-only: to send a picture from the desktop, take the chat over.
4. Hand the bytes from the door straight to the backend, and keep nothing.

## Decision Outcome

Chosen option: 1. The path exists and is tested. The doors need only bring bytes to it, and the ruling names both.

### 1. One path

A door does three things: get the bytes, save them with `files::save_bytes`, and send a message whose context names them. Everything after that is today's desktop code, for Claude and for OpenCode.

What changes in `ST/agent/`, which stays free of Tauri:

- **`HostChats::send` takes a message, not a text**: `{ id, text, prompt, context }`, the same split as the pane's: `text` is what the user wrote and is what the note records, `prompt` is what the model gets, and is `text` when absent. The four empty contexts go. The caller gives the id, a UUID, so a repeated send can be recognized.
- **The lines about attached files get one source.** Their words move to `apps/desktop/shared/agent-chat-files.json`. The desktop's `buildPrompt` and a small Rust function read them, with shared test vectors. **Whoever saves the file writes its line**: the pane for a local chat, the host for every file it saved itself, from the room or from the desktop, as only it knows the name. The Rust function adds to the `<references>` block of a prompt that has one, or starts one. So no line comes twice, and none is in the note.
- **Shared texts stop naming Claude** (`ST/agent/files.rs:206`, `:233`, `:240`).
- **The checks run before the note is written.** The host records a message before it sends it, so a refused one would otherwise stay in the note.

### 2. A model that cannot read images

**One field, filled by each backend.** `AgentModel` gets `images` and `pdfs`, each yes, no or unknown.

- OpenCode: from its API, `capabilities.input`.
- Claude: **unknown**, as its list does not say. All current Claude models read images, by the vision page.
- The kept list (`ST/agent/model_cache.rs`) gets the fields and a new version number. An older file is read as "unknown".

**Unknown is sent; only a "no" refuses** (decided in auto mode, review; alternative: refuse unless the model says yes, which would block Claude and most self-hosted models). If the provider then refuses, its error shows like any other.

**The whole message is refused, text included** (decided in auto mode, review). The text is nearly always about the picture, and an answer without it looks like the model saw it. The alternative is to send the text alone and say so: one step less for the user, and a wrong answer now and then.

| Where                                      | What the user sees                                                                                                                        |
| ------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------- |
| The room                                   | "`<model>` cannot read images. Choose another with `!model`, then send it again." Nothing is downloaded                                   |
| The pane, local or on a server             | The picture stays in the composer with "`<model>` cannot read images", and Send is off. The user changes the model or removes the picture |
| A model changed after a message was queued | The message goes, as it was accepted. The provider's error shows                                                                          |

The rule is one function in `ST/agent/files.rs`, asked before any send. The pane shows the same answer earlier. **It changes the local desktop too** (decided in auto mode, review): today a picture goes to an OpenCode model that cannot read it. What OpenCode then does was not tested.

PDFs follow the same rule with `pdfs`.

### 3. Limits

| Limit                                 | Value                                                                                                                          | Alternative                                                             |
| ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------- |
| Types                                 | Those of `agent-chat-files.json`: PNG, JPEG, GIF, WebP, PDF. Decided by the first bytes (`sniff_extension`), not by the sender | Images only                                                             |
| One file, on a server                 | **20 MiB**, the server's read limit (`code_files::max_read_bytes`)                                                             | The desktop's 50 MiB. Each file enters the vault's Git history for good |
| Files in one message                  | 10                                                                                                                             | No limit                                                                |
| All files of one message, as received | 60 MiB                                                                                                                         | None. They are held in memory until the message goes                    |
| All files of one message, as sent     | 22 MiB, today's limit for one PDF                                                                                              | None                                                                    |
| One picture, as sent to the model     | At most 7 MiB and 3,000 pixels a side. **A larger one is made smaller**, to 2,576 pixels                                       | Refuse it. Then most phone photos are refused in a long chat            |
| PDF pages                             | Not counted on a server (the count needs PDF.js, in the window). The provider refuses a longer one                             | A page counter in Rust: a new dependency                                |

All are **(decided in auto mode, review)**.

**Making smaller** happens in `load_parts`, for every chat, the desktop's too. The file in the vault stays as it came. It uses the `image` crate we already have, with its own limits on (16,000 pixels a side, 256 MiB of memory), follows the photo's rotation, and runs one at a time. The copy is a JPEG. A picture with transparency stays a PNG, unless that is still over 7 MiB: then it is a JPEG on white. A GIF is never changed (its decoder is not built in): over the limit it is refused. HEIC, the iPhone's own format, is refused with "Send it as JPEG or PNG".

**First step of lane A, before this is built:** find out in a temporary folder, with a generated picture, whether the `claude` program already makes a large image smaller on its own. If it does, only OpenCode needs this and the step moves behind its adapter.

**Over the control channel** a file goes in pieces of 1 MiB. The 4 MiB frame limit stays, because it holds before a device is known. The alternative, a larger frame, would let anybody who can connect make the server reserve that memory.

### 4. Where the bytes live

**In the chat folder's `assets` folder in the vault**, as on the desktop (decided in auto mode, review; alternative: the server's data folder, where another computer would never get them). So the note shows the picture on every computer that syncs the vault, and `images` in the note's message lists it, written by the shared fold.

**The agent sees the picture again** as on the desktop: the backend's own session keeps it. When that session is gone (another computer takes the chat over, a new program session), the model gets a replay of the text only (`chat_store.rs:3803-3863`). **The replay will name the files**, as `(attached: <path>)`, so the agent can open one with its read tool (decided in auto mode, review; alternative: as today, where the model is not told a picture existed). The handoff summary gets the same line.

**Deleting a chat deletes its files** (decided in auto mode, review; alternative: leave them, as today). Only files in `assets` that no other chat note names, and to the same trash as the note. It is done for desktop chats too, by the one delete function. A branched chat keeps its files alive, as it names them. Archiving keeps them. **Git's history keeps every picture**, as it does every deleted note.

### 5. From the room

**What is taken:**

| Matrix message                      | Result                                                                       |
| ----------------------------------- | ---------------------------------------------------------------------------- |
| `m.image`                           | Taken, from encrypted and plain rooms alike, by today's room rules           |
| `m.file` that is an image or a PDF  | Taken: "send as file" is how a phone keeps the full picture                  |
| Sticker                             | Ignored, as today: no handler                                                |
| Audio, voice, video, any other file | "Only text, images and PDFs work here.", at most once in 10 seconds as today |
| A picture in the control room       | "Send pictures in a chat's room."                                            |

PDFs are more than the ruling asks (decided in auto mode, review; alternative: images only). They use the same path and cost one line.

**Who.** A sender who is not on the list, or whose device is not verified, gets the silence they get today. `admit` and `may_drive` are asked **before** the download, and again before the message goes, as a pairing can end in between.

**The caption is the message.** In Matrix, `body` is a caption when `filename` is there and differs. A caption is never a command: `!stop` under a picture is text. A picture without a caption goes to the agent on its own.

**Several pictures in a row** arrive as separate events. The gateway waits **2 seconds** after the last picture, then sends them as one message. A text that follows in that time joins them and sends at once (decided in auto mode, review; alternative: one message each, so an agent starts on the first picture alone).

**A reply to a picture attaches it again**, when that picture is among the last 100 of the chat's rooms since the server started. Otherwise the text goes alone: the picture is in the conversation already (decided in auto mode, review; alternative: never).

**Order.** While a picture is on its way, later messages of that room wait behind it. `!stop` does not wait, and drops the pictures not yet sent.

**The download** follows the outbox pattern: outside the engine's lock and outside the 4-second limit of other requests.

1. The declared size is checked first. It is only the sender's claim.
2. The download gets 60 seconds in all, retries included, and is dropped when its progress passes 20 MiB. At most one per room and two per server.
3. The SDK decrypts and checks the hash. `use_cache` is off, or a second copy would stay in the SDK's store.
4. Bytes, then type, then `save_bytes` under a name Writer makes (`photo-<date>-<n>.jpg`). The sender's file name is never used in a path.

The adapter keeps the media handle, which holds the decryption key. The core sees an opaque id, so it stays free of the SDK. `Debug` of the handle is redacted.

**What the room says when it fails**, one line each: "That picture is over 20 MB.", "Could not get that picture. Send it again.", "Only JPEG, PNG, GIF and WebP pictures work here. Send it as JPEG or PNG." When one of several fails, none is sent, and the line says which.

### 6. From the desktop

**Yes, the desktop may write in a chat it follows on a server** (decided in auto mode, review; **the first point for the maintainer**). The ruling names the "remote chat" as a door for images, so that door must be open for writing. The composer of a followed chat works while the server is connected.

**What it reverses:** "Follow is read-only; no mutating command exists for a follower." in the [server mode ADR](2026-12-22-run-writer-headless-as-a-self-hosted-server-with-a-matrix-gateway-and-a-desktop-control-channel.md) (Follow). A dated note there says so. The alternative is to keep that sentence: Follow stays read-only, the desktop half of this phase falls away, and Take over is the only way to answer from the desktop.

**What ownership means now.** The server still owns the chat. A message from the desktop is delivered to the owner, like one from the room, and does not take the chat over: the owner and its epoch do not change, and the desktop never writes the note. Take over stays, and is only for moving the chat to this computer.

**The server stays the only writer.** The desktop asks, and the host sends the message through `HostChats::send`, like one from the room. The desktop then sees it come back through the events it follows. Two people writing at once are two messages in the order the server got them.

Three commands on the control channel, for a paired device:

| Command                                                         | What it does                                                                                                                                                                                                  |
| --------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `chat.file.put { uploadId, name, size, offset, bytes }`         | One piece, at most 1 MiB. The size is refused at the first piece when too large. The last piece answers a file id. One open upload for a connection, in memory, dropped after 60 idle seconds or when it ends |
| `chat.send { chatId, messageId, text, prompt, context, files }` | Saves the files into the chat's `assets` and sends. **Repeating a `messageId` answers the first result** and sends nothing                                                                                    |
| `chat.file.get { chatId, path, offset }`                        | A piece of a file the chat's note names, and of no other path. For a picture the desktop's copy of the vault does not have yet                                                                                |

- **A picture from the vault is uploaded too**, not only named: the server's copy may be behind.
- **Finished uploads wait in the connection's memory** for their `chat.send`, at most 60 MiB together, and go with the connection or after 60 idle seconds. A `chat.send` that names a file no longer there is refused, and the pane uploads again.
- **During a turn** the message is queued, as in the pane. During a handoff it is refused with today's sentence.
- **A failure gives everything back**: text and pictures return to the composer, with the reason. After a lost connection the pane sends the same `messageId` again.
- **Picks other than files** (`[[notes]]`, folders, a selection) go in `context`, and in the `prompt` the pane builds with them. An uploaded file is in neither: the host adds it. The host checks that each path is in its vault.
- **When the chat has a room, the room shows it**: "From the desktop: `<text>`" and "2 pictures" (decided in auto mode, review; alternative: nothing, and the room sees an answer to a question it never saw). The picture itself is not posted: that is the outbound half.
- An older server answers `unknown_command`. The composer then stays off, with "Update the server to reply from here."

**Take over and Move to server** carry no bytes. The files are in the vault, and its sync carries them. Until it has, the pane shows the missing-file icon, or fetches the picture while the server is connected.

### 7. The other direction

**Out.** The gateway does not post pictures: a chart or a drawing needs a renderer without a window, and the maintainer parked it on 2026-12-25 as too big. An image file the agent made could be posted without one, and is left as a question.

### 8. Security notes

Recorded for the maintainer. No feature was cut for them.

- **A picture can carry instructions to the model.** Only the user can send one, but they may forward a stranger's. It has the weight of pasted text today.
- **Decoding happens in the server's process** when a picture is made smaller. The `image` crate is safe Rust with limits, and it runs only for a large picture of a listed user. The alternative is to refuse large pictures.
- **A download holds at most 20 MiB, two at a time**, plus one piece in flight. The declared size cannot raise it.
- **The bytes are never run, served or shown by the server.** SVG is not a type of the list.
- **A paired device can now make the server's agent act.** Until now it could follow, take over and, with phase 15, answer a card.
- Names, captions, paths and keys are never logged: only the kind, the size and the result.

### 9. Dependencies

None. `image`, `matrix-sdk` and `serde_bytes` are there. GIF or HEIC decoding would each need the maintainer's approval, and neither is proposed.

### Non-goals

- No pictures, charts or drawings from the bot to the room.
- No voice, audio or video.
- No steering of a running turn from a room or a followed chat.
- No text recognition for models that cannot read images, and no automatic change of model.
- No removal of pictures from Git's history.
- No count of PDF pages on a server.

### Consequences

- Good, because a photo from a phone and a screenshot from the desktop both reach the server's agent.
- Good, because the desktop can answer in a server chat without moving it.
- Good, because the desktop gets the model check, the smaller pictures and the cleanup from the same code.
- Bad, because every picture enters the vault's Git history for good, on every computer.
- Bad, because a followed chat now has two doors to write to, which must keep one order.
- Bad, because a server that stops while it fetches a picture loses it: Matrix does not send the event again. The user sees no answer and sends it again.
- Neutral, because Claude's answer to "can this model read images" stays "unknown" until its program says it.

## Implementation Plan

On the branch of phases 15 and 16, `feat/phase-15-server-parity`, with a stacked pull request and one blind review for each lane. Lane A first, then B and C side by side. Lane C needs phase 15's cards lane, which works in the same files.

**Lane A: the shared path**

- `ST/agent/files.rs`: the capability rule, the count and total limits, the smaller copy, the neutral texts, the two attachment lines. Only this file names the `image` crate, with a boundary test.
- `ST/agent/backend.rs`, `ST/agent/model_cache.rs` (version 2), `ST/agent/claude_stream.rs` (unknown), `F/opencode/rust/driver.rs` (from `models.rs`): the two fields. `F/agent/web/bindings.ts` is generated. `F/agent/web/lib/live-models.ts` is the twin.
- `ST/agent/host_chats.rs`: the message type, the checks before the note. Its callers in `G/` keep sending text until lane B.
- `ST/agent/chat_store.rs` and `F/agent/web/lib/chat-note.ts`: the replay names files, with its shared goldens; delete takes the unused files along.
- `F/agent/web/components/composer.tsx`, `F/agent/web/lib/chat-files.ts`, `F/agent/web/lib/context-text.ts`: the reason in the composer, the shared words.
- `apps/desktop/shared/agent-chat-files.json`: words and limits. Its comment gives 32 MB as the request limit, which the page no longer says.
- `SPECs/native-agent-spec.md`.

**Lane B: the room**

- `G/core/transport.rs`: `MessageEvent` gets a list of media (kind, declared size and type, caption, opaque id); `GatewayTransport::fetch_media(id, limit)`.
- `G/matrix/matrix_transport.rs`: `incoming_kind`, the download, the redacted handle.
- `G/core/engine.rs`: `handle_attachment` becomes the waiting batch of a room; one outbox action for the download; the texts. `G/core/agent.rs`, `G/host_agent.rs`: `AgentPort::send` takes the message.
- `G/core/test_support.rs`: the fake transport serves media.
- `SPECs/server-mode-spec.md` §1.1, §6.6; `docs/ideas/gateway-attachments.md` (inbound is done).

**Lane C: the desktop**

- `ST/control/commands.rs`: the three commands. `ST/control/uploads.rs` (new): the open upload, free of Tauri.
- `F/server/rust/connection.rs`, `F/server/rust/commands.rs`: send, upload, fetch. `W/lib/features/remote-chats.ts`: `send` and `file` on `AgentRemoteChat`.
- `F/agent/web/components/composer.tsx`, `F/agent/web/stores/agent-store.ts`: a followed chat sends through the point. The agent feature never names `server`.
- `G/core/engine.rs`: the line in the room.
- `SPECs/server-mode-spec.md` §3.4, §4.3, §4.4, §6.10.

**Patterns to follow:** `ContextRef` and `load_parts` for files; the outbox actions of `G/core/engine.rs` for IO outside the lock; `Rpc`/`Adapted` for a control command; a UUID as the message id (`ST/agent/runner.rs:3504` refuses another), made by the gateway for a room message; `bounded_call` for a time limit; `test_script` for a test that starts a program.

**Patterns to avoid:** a second list of file types; a type or a path taken from the Matrix event; an `if` on a backend's name; base64 in a control message (`serde_bytes` is there); holding the engine's lock during a download; writing the message to the note before it is checked; bytes in an `AgentEvent`.

**Configuration:** no new setting. **Migration:** none; notes keep their format.

### Verification

No test reaches a Matrix server, a real model or a user's vault.

- [ ] A shared vector file gives the same attachment lines in TypeScript and in Rust, for an image, a PDF, two images and a name with spaces.
- [ ] The fake `claude` gets an `image` block with the right type and bytes, and the OpenCode fake a `data:` file, from a room message and from `chat.send`: idle, queued during a turn, and as the first message of a chat.
- [ ] A chat note golden with an attachment: the host's fold and the pane's write the same bytes. For a message from the desktop with a `[[note]]` and a picture, the note holds only what was typed, and the prompt has one `<references>` block with each line once.
- [ ] A model with `images: no` refuses in the room, over `chat.send` and in the pane. The fake transport counts no download, the note is unchanged, no program starts. A model with "unknown" is sent. A kept list of version 1 reads as "unknown".
- [ ] A 4,032 x 3,024 JPEG with a rotation reaches the fake upright and at most 2,576 pixels a side, and the file in the vault is byte for byte the one sent. A picture that claims 60,000 x 60,000 pixels is refused with no large allocation.
- [ ] The fake transport sends an encrypted image event: it is fetched, saved in `assets` and named in the note. A failed hash gives the one line and leaves no file.
- [ ] A declared size over 20 MiB downloads nothing. A small declared size with 30 MiB behind it is dropped past 20 MiB. A download that never ends ends after 60 seconds (paused clock), and the room's next message goes on.
- [ ] A sender not on the list, a device not verified, and a user removed during the download: no message, no file, no answer.
- [ ] Three pictures within 2 seconds and then a text are one message with three files. A picture alone goes after 2 seconds. A text sent after a slow picture arrives after it. `!stop` during a download drops it. An 11th file is refused.
- [ ] A caption `!stop` is sent as text. A file called `../../x.png` is saved under Writer's name in `assets`. A `.png` that is an HTML file is refused.
- [ ] `chat.file.put`: pieces out of order, over the size, two uploads at once, finished uploads over 60 MiB, a lost connection. Nothing stays in memory or on disk.
- [ ] `chat.send` leaves the chat's owner and epoch as they were, and the desktop writes no note.
- [ ] `chat.send` twice with one `messageId` gives one message. It is refused for a chat the server does not own, during a handoff and for a path outside the vault. `chat.file.get` refuses a path the note does not name, by `..` and by a link too.
- [ ] A lost connection during a send returns text and pictures to the composer. An older server leaves the composer off, with its reason.
- [ ] Deleting a chat moves its own files to the trash, keeps one that a branched chat names, and never touches a file outside `assets`. The same for a desktop chat.
- [ ] A boundary test: only `ST/agent/files.rs` names the `image` crate, and `G/core/` names nothing of `matrix_sdk`.
- [ ] A marker in a file name, a caption and the bytes is in no log.
- [ ] By hand (the maintainer): a phone photo in an encrypted room; two photos with a caption; a screenshot from the desktop in a followed chat; an OpenCode model that cannot read images.

## Pros and Cons of the Options

### 1. The desktop's attachment path for both doors (chosen)

- Good, because both backends, the note, the queue and the display work already.
- Good, because a picture shows on every computer with the vault.
- Bad, because pictures grow the vault and its history.
- Bad, because the desktop needs a send command, an upload and a changed rule about Follow.

### 2. A path in the text

- Good, because it needs no change in the backends, and works with any model that has a read tool.
- Bad, because the model must decide to open it, which costs a call and may not happen. Whether OpenCode's read tool gives a picture to the model was not tested.
- Bad, because it is a second way beside the desktop's, and nothing would know whether the model can read images.

### 3. The gateway only

- Good, because it is about half the work, and Follow stays simple.
- Bad, because the ruling names "gateway or remote chat". Taking a chat over ends the server's work on it.

### 4. Straight to the backend

- Good, because nothing is stored: no Git growth, no cleanup.
- Bad, because the note would say nothing about the picture, and a chat that is taken over or resumed would lose it.
- Bad, because a server's chat would differ from a desktop's.

## More Information

**For the maintainer to answer:**

1. The desktop may write in a followed chat (section 6). This was decided in auto mode: is it right? If not, lane C falls away and Take over is the way.
2. When the model cannot read images, refuse the whole message, or send the text without the picture?
3. PDFs from the room too, or pictures only?
4. Should deleting a chat delete its pictures, on the desktop as well?
5. Is 20 MB for one file right on a server, given that Git keeps each one?
6. Should the room show what was written from the desktop?
7. Should the bot post an image file the agent made (not a chart or a drawing)? Not in this phase.

**Not tested here:** whether the `claude` program makes a large image smaller itself (first step of lane A); what OpenCode does with a picture for a model that cannot read it; how Element's apps send several pictures (one event each is what the protocol has).

**Sources**, read on 2026-12-31: [Claude's vision page](https://platform.claude.com/docs/en/build-with-claude/vision), the [Matrix client-server specification](https://spec.matrix.org/latest/client-server-api/#mimage) on captions and encrypted files, the published source of `matrix-sdk` 0.21.0, and the code at `0b9f66b4`.

**Revisit** when Claude's program lists what a model can read, when a renderer without a window exists, or when pictures make a vault's Git sync slow.

- **2026-12-31, as built (lane A; decided in auto mode, review).** OpenCode makes a large image smaller too, so "only OpenCode needs this" is false; Writer's smaller copy is made for both. Section 4's delete rule is wider than "no other chat names it": a picture or PDF of a deleted chat goes to the trash only when **no vault file** names it, a note as well as a chat (`chat_store::own_files`). "No program starts" for a refused message has one exception, OpenCode's first message, which needs its server to know what the model reads. At most 10 images and PDFs are in one message.
- **2026-12-31, section 5 as built (lane B; decided in auto mode, review).** A plain room's picture is not taken: the room rules drop every event that is not encrypted. Only messages for the agent wait behind a picture; commands, card answers and reactions do not. The download has a thread of its own and is not an outbox action. Nothing is fetched before the 2 seconds are over; a group closes after 20 seconds at most, 60 seconds are for each file, 120 for a message, and 20 messages can wait in a chat. `!stop` drops the texts that wait. The refusals are the sentences of `FileRefused`, one source for every door; a file that did not come has its own line. The core names a file by its room and event (`fetch_file(file, limit, within, cancel)`). A replied-to picture is attached only from the chat's last 100 files and from listed users. A server that stops during a fetch loses the picture and says nothing.
- **2027-01-01, section 8, the download's limit (decided in auto mode, review).** The SDK reserves memory from the `Content-Length` of the homeserver before Writer can look at it. Writer therefore asks for the size first and downloads in a second request, cut at the limit. Left open: a homeserver that answers the second request differently can send an unbounded body for up to 60 seconds. Decrypting a bounded download by ourselves would close it and needs `matrix-sdk-base` as a direct dependency (it is in `Cargo.lock` already). That was **not approved and not added**; it is a question in `TODOS.md`.
- **2027-01-01, as built (lane C; decided in auto mode, review).** `chat.file.put` also carries `chatId` and `messageId`, so ownership and totals are checked before the first byte. Refusals are typed replies (`state: refused`); files that are not there at `chat.send` are a `conflict`. The follow snapshot has `takes`, and without it the composer says "Update the server to reply from here." The remote-chats point has `picture`, not `file`: PDFs are not fetched back. The desktop sends pieces of 256 KiB, the host takes 1 MiB. A message is delivered at most once, "delivered" means that the agent took it, and `chat.send` answers `taken` for one the note already holds. The text stays in the composer until the server has the message; one refused after the note has it stays there marked unsent, with its files. Any paired device may write in a chat that the host owns.
- **2027-01-01, the room's line for a desktop message: a UX and security conflict (decided in auto mode, review).** The room shows what a desktop writes, which conflicts with the earlier sentence that no Matrix message ever contains a secret's value. The safer option was to show only that a desktop wrote, or nothing. The text stays, because a room that shows answers without their questions cannot be followed. Risk accepted: a secret's value typed on a desktop as a chat message is posted in the chat's encrypted room, unless a card asks for a secret and the value is no plain word. Hiding the host's stored values with the existing `Scrubber` would reduce it later.
- **2027-01-01, when the room listens (decided in auto mode, review).** A chat with a room is opened for it while the bot is logged in: when the gateway starts, at a login, when the chat is given to this host (before the giver has its answer), and at each look at the notes. What a desktop writes while the bot is logged out is not posted later; with the homeserver away it waits.
- **2027-01-01, switching the gateway off (decided in auto mode, review).** It ends the running turn of every chat with a room, also one that a desktop started, with its note whole. Letting that turn go on needs a record of who asked for each turn: an open question for the maintainer.
- **2027-01-01, section 6 is confirmed (ruled by the maintainer).** "The desktop may write in a chat it follows on a server without taking it over (what is built now). This one". It answers question 1 above. The server stays the owner and the only writer of the chat.
- **2027-01-01, section 8 and 9, `matrix-sdk-base` is a direct dependency (approved by the maintainer on 2027-01-01: "Approved we need it any official SDK is fine").** It is `=0.21.0`, the version `matrix-sdk` already brought, so `Cargo.lock` gets no new package; only `G/matrix/` names it, with a test over the whole app. This closes what the note on the download's limit left open. Writer asks for a file once, for a plain and for an encrypted one, reads at most the limit within the file's time, and lets the SDK's `AttachmentDecryptor` decrypt an encrypted one and check its hash in memory. The limit counts the bytes on the wire: the request goes through a client of Writer's own that decompresses nothing (the SDK's does, and a gzip stream that decodes to nothing would never reach a limit), follows 3 redirects at most and sends no `Referer`. There is no second request to answer differently, and no size in a header reserves memory. An encrypted file is in memory twice for a moment, encrypted and decrypted, as it was with the SDK's download. Not covered: the SDK reads the homeserver's other answers (a sync, for example) without a limit in bytes. A redirect to an internal address is still followed, without the token; refusing private addresses needs a decision of its own, as home servers use them. A file at a plain address in an encrypted event is neither decrypted nor checked. Not proven: a real homeserver.
