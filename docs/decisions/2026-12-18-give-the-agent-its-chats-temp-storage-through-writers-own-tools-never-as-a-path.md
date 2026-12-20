---
status: accepted
date: 2026-12-18
decision-makers: Writer maintainers
---

# Give the agent its chat's temp storage through Writer's own tools, never as a path

## Context and Problem Statement

ADR [2026-12-17](2026-12-17-give-each-chat-one-temp-folder-shared-by-its-python-and-skill-runs-and-the-agent-cleared-when-the-chat-or-writer-closes.md) gave each chat one temp folder in Writer's app data: the `TMPDIR` of its `run_python` and `skill_run` calls, deleted when the chat closes. Its section 3 ("For the agent") handed the same folder to the agent as a path: Claude is launched with it as `--add-dir`, the Writer block tells the agent the path, and Writer's shell rules do not ask for a path inside it.

A path is the wrong handle. Once the agent holds it, every one of its tools can name it: Read, Write, Edit, Grep, Glob and any shell line. Two things followed:

- The agent's file tools and shell on that path showed approval cards, in a folder that is Writer's own and made for that chat.
- Making those calls card-free, while keeping one chat out of another chat's folder, meant Writer answering every file tool and parsing every shell line (flag tables per program, a followed `cd`, a raw-text scan for other chats' paths). A lane built this (`feat/chat-temp-card-free`, 13,400 lines, never merged). Three adversarial reviews each found new ways through, and false refusals of ordinary commands. On 2026-12-18 the maintainer stopped it: that is a harness around the agent's own tools, not what was asked. The ask was the sandbox's temp storage, and a way for the chat's model to get what is stored there.

Constraints found in the code:

- The app knows the chat of a tool call: Writer's tools run inside the app as that chat (`ipc::ChatHandle`; in-process for Claude through `cli::mcp::handle_in_band`, over the app socket for the stdio `writer mcp` that OpenCode uses). `ChatHandle::temp_root()` already gives a run its chat's folder, never from a call's arguments.
- Writer's tools are described once in the command registry (`cli/registry.rs`) and contributed by features through the `Feature` trait; the same description serves the MCP tool, the `writer` CLI command and the tool row in the chat (ADR 2026-12-16).
- The folder's life, cap (2 GiB) and sweep live in `pysandbox/chat_tmp.rs`.

## Decision Drivers

- Simple: no parsing of the agent's shell lines, no answering of the backend's own file tools, no refusal engine.
- Isolation by construction: a chat cannot name another chat's storage at all.
- No card for the chat's own scratch space.
- The same on Claude and OpenCode, and on any later backend, with no per-backend code.
- One owner of the storage (Writer), one way in for the model (Writer's tools).

## Considered Options

- **A. Tools only.** The agent gets no path. Writer serves three tools on the chat's temp storage: list, read, write.
- **B. Path plus card-free answers** (the stopped lane): Writer answers the backend's file tools and shell for paths in the folder and refuses other chats' folders.
- **C. Path with the normal rules**: keep section 3, accept the cards.

## Decision Outcome

Chosen option: **A**, decided with the maintainer on 2026-12-18. B is a harness around tools Writer does not own and cannot be made complete. C keeps cards on Writer's own folder and still lets a chat in plan or auto mode read another chat's folder by path.

This supersedes section 3 ("For the agent") of ADR 2026-12-17. Sections 1, 2 and 4 to the end of that ADR stand: the folder, its life, its cap, and its use as the runs' temp do not change.

### 1. What the agent is given

- **No path.** The backend is no longer launched with the folder as an extra working folder (Claude's `--add-dir` entry for it goes; OpenCode's permission rules for it go). The Writer block, the `files=` text and the `writer-python` and `writer-skills` skills no longer name the path. Writer's shell rules lose their special case for it.
- **One sentence instead** (one wording, `chat_tmp::SENTENCE`, the bundle version bumped): each chat has temp storage; `run_python` and `skill_run` reach it as `$TMPDIR`; the agent lists, reads and writes it with `temp_list`, `temp_read` and `temp_write`; it is deleted when the chat closes, so anything to keep goes into the vault.
- **The path is redacted from what a run returns** (maintainer, 2026-12-18), the way a secret's value is: before a `run_python` or `skill_run` result goes back to the agent, every spelling of the chat's temp folder path in its output, error text, hints and write report is replaced by `$TMPDIR`. It goes through the one scrubber that already does this for secrets (`pysandbox/secrets.rs` `Scrubber`, `Reply::scrubbed`), given the path as one more value, so there is one redaction pass and one place that knows what leaves a run. Spellings covered: the path as Writer made it, its canonical form (`/private/var/...` for `/var/...` on macOS), and the firmlink form (`/System/Volumes/Data/...`). The replacement keeps the rest of the path, so `<folder>/out/a.csv` reads `$TMPDIR/out/a.csv`: that is the relative path `temp_read` takes (`out/a.csv`), and the tools accept a leading `$TMPDIR/` and drop it. Writer's own messages that named the folder (the full-folder line, the `/tmp` hint) say `$TMPDIR` too.
- The redaction is a courtesy that keeps the agent on the tools, not a security boundary: a script can still print the path in pieces or encoded. If the agent learns it that way and uses Read or a shell line on it, that is an ordinary path outside the vault under the backend's ordinary rules. Writer does nothing special for it, in either direction.

### 2. The tools

Three tools, described once in the command registry, so each is also a `writer` CLI command and a readable row in the chat:

| Tool         | Arguments                             | Result                                                                                          |
| ------------ | ------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `temp_list`  | `path` (optional sub-folder)          | names, sizes, kinds (file or folder), modified times, of that level; the total used and the cap |
| `temp_read`  | `path`, optional `offset` and `limit` | the file as it is (see below)                                                                   |
| `temp_write` | `path`, and `text` or `base64`        | the file written (created or replaced), its size                                                |

- **The chat is the caller, never an argument.** The tool resolves `ChatHandle::temp_root()` of the chat the call runs as. No tool takes a chat id, a root or an absolute path. A call that runs as no chat (the `writer` CLI in a terminal, an outside MCP client) is refused in one line: there is no chat temp storage here.
- **`path` is relative to the storage.** Refused, in one line each: an absolute path, a `..` component, an empty name, a path through a symbolic link, a file with more than one hard link (the sandbox rule of ADR 2026-12-17 already hides those from runs), a special file. Resolution opens each component without following links, so a link planted by a script cannot lead a tool out. Parent folders of a written file are made.
- **No card, in every mode.** These are Writer's tools on Writer's storage for this chat. They are read-only-role safe for `temp_list` and `temp_read`; `temp_write` follows the role rule of other writing tools of Writer (a read-only sub-agent may not write).
- **A file is given back as it is** (maintainer, 2026-12-18): text as text; an image as an image content block the model sees; any other binary file as an embedded resource with its bytes in base64, which is the protocol's own way to carry bytes. The media type is sniffed from the bytes, not trusted from the name.
- **Bounds** (decided in auto mode, review): a result has to fit a model's context and the protocol's message size.
  - Text: at most 256 KiB a call. A larger file comes back in parts: `offset` and `limit` count bytes, cut at a character boundary, and the result says the total size and where the next part starts.
  - Image or other binary: at most 5 MiB a call. A larger one is refused with its size and type, and the hint that a script can cut or convert it.
  - `temp_write`: at most 5 MiB a call, and the storage's existing cap (`chat_tmp::check_room`, 2 GiB) refuses a write that would pass it, with the same full-folder line a run gets.
  - `temp_list`: at most 1,000 entries of one level, the rest counted.
- **No delete tool.** Writer deletes the storage with the chat; a script can remove files inside its run.
- What the tools return is untrusted data to the model, like any tool result; the skills' guidance already says files there are untrusted.
- Nothing of it is logged: no path, no file name, no content. The tool row in the chat shows the tool and the relative path the model gave, as other Writer tool rows do; the chat note keeps what tool rows keep today.

### 3. Where the code lives

| Fact                                                         | Its one home                                                                                                                                                 |
| ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| The storage: place, life, cap, sweep                         | `pysandbox/chat_tmp.rs` (unchanged)                                                                                                                          |
| Safe resolution of a relative path inside it, read and write | one new Tauri-free module beside it (`pysandbox/chat_tmp_files.rs`): `list`, `read`, `write`, each taking a `TempRoot` and a relative path                   |
| The three tools' names, arguments, texts                     | the command registry, contributed once through the `Feature` trait by the feature that owns the runs' shared pieces; live while `python` or `skills` is live |
| Which chat a call is                                         | `ChatHandle` (unchanged)                                                                                                                                     |
| The sentence the agent is told                               | `chat_tmp::SENTENCE` (reworded)                                                                                                                              |

No backend-specific code: Claude gets the tools in-process, OpenCode through `writer mcp`, both from the registry.

### Consequences

- Good: a chat cannot reach another chat's temp storage through Writer, by construction; no card on the chat's own scratch space; one small module in place of a gate around the agent's tools.
- Good: the same on every backend.
- Bad: the model cannot point a search tool at the storage; it lists and reads. A script can search it.
- Bad: a large binary costs base64 in the model's context; the 5 MiB bound keeps it finite.
- Neutral: a backend in a mode that reads any path without asking can still read any chat's folder by its real path, exactly as it can read any other file of the user's account. That is the backend's rule for paths outside the vault, not something this storage adds, and the path is no longer given to it.

## Implementation Plan

- **Remove** (base branch, from PR #86): the folder in `add_dirs` (`agent/session.rs`), OpenCode's rules for it (`features/opencode/rust/config.rs` / `modes.rs`), the shell rules' special case for it, the path in the Writer block (`agent/writer_prompt.rs`), and the path in the `files=` and skill texts. `ChatHandle::temp_root()` and everything of sections 1 and 2 of ADR 2026-12-17 stay.
- **Add** `pysandbox/chat_tmp_files.rs` (Tauri-free, no logging): component-wise resolution without following links, the refusals of section 2, `list`, `read` (text or bytes, sniffed type, bounds), `write` (atomic: temp file in the same folder, then rename; `check_room` first).
- **Add** the three commands to the registry with their MCP shapes; results map to MCP content: text, image, embedded resource (blob). Check OpenCode's handling of image and blob results against `features/opencode/contract/openapi.json`; where it cannot carry one, the result degrades to the size-and-type line, said in the spec.
- **Texts**: reword `chat_tmp::SENTENCE`; update `writer-python` and `writer-skills`; bump `BUNDLE_VERSION`; tool tables in `shared/agent-tools/<backend>.json` only if Writer's own tools are listed there.
- **Spec first**: a dated section in `SPECs/agent-python-sandbox-spec.md` ("The chat's temp storage and its tools") and a line in `SPECs/writer-cli-spec.md`.
- **Redaction**: hand the chat's temp folder path (its three spellings) to the run's `Scrubber` beside the secret values; replacement text `$TMPDIR`; the tools strip a leading `$TMPDIR/`.
- **Tests**: a run that prints `$TMPDIR`, a file path inside it, and the canonical spelling returns `$TMPDIR` in output, error and report, with a secret in the same output still redacted; the module with fakes and real temp dirs (each refusal; a link and a hard link planted inside; paging at a character boundary; the bounds; the cap); a tool call as chat A cannot list, read or write chat B's storage (two sessions, same app); a call as no chat is refused; no card is raised in ask, plan and auto modes; the launch no longer carries the folder (Claude argv, OpenCode config); the sentence test.
- **Not in this work**: the stopped lane's code (branch `feat/chat-temp-card-free` stays local and unmerged until the maintainer says to delete it); any answering of the backend's own file tools or shell.

### Verification

- [ ] `temp_list`, `temp_read`, `temp_write` appear once in the registry and serve Claude and OpenCode with no backend-specific code
- [ ] A file a `run_python` wrote to `$TMPDIR` is read back with `temp_read`, and a file from `temp_write` is read by the next run
- [ ] No tool accepts a chat id or an absolute path; `..`, a symbolic link, a hard-linked file and a special file are refused
- [ ] A call as chat A cannot reach chat B's storage; a call as no chat is refused
- [ ] No approval card for the three tools in any mode
- [ ] The backend launch and the texts no longer carry the folder's path
- [ ] A run that echoes its temp folder path returns `$TMPDIR` in its place, in output, errors and the write report
- [ ] Text pages at 256 KiB; an image returns as an image; other binary as a base64 resource; over 5 MiB is refused with size and type
- [ ] Nothing logs a path, a name or content of the storage
- [ ] `node scripts/check-adr.cjs --dir docs/decisions` passes

## More Information

- Decided with the maintainer on 2026-12-18: tools only and no path; list, read and write; a file is given back as it is, base64 where the protocol needs it; for Claude and OpenCode alike.
- Added by the maintainer on 2026-12-18: the folder's path is treated like a secret value in a run's result and redacted to `$TMPDIR`.
- Decided in auto mode, review: the tools accept a leading `$TMPDIR/`; the bounds (256 KiB text, 5 MiB binary and write, 1,000 entries), no delete tool, refusing a call that runs as no chat.
- The vault's shell gate allowing `sort --files0-from`, `md5sum -c` and `strings @list` (found by the stopped lane's review, older than it) is tracked in `TODOS.md` on its own.
- Approved by the maintainer on 2026-12-18.
- 2026-12-18, as built and after its review (decided in auto mode, review):
  - **Bounds.** A text read returns 64 KiB by default and up to 192 KiB with `limit` (Writer's tool result cap is 200 KiB, and a default page has to fit a backend's own limit for a tool result). An image is capped at 3.75 MiB (5 MiB once in base64, the model API's limit); other binary at 5 MiB. A write over the socket route is bounded by its 1 MiB line; the tool's text says so.
  - **Secrets.** While a run that was given a secret is in flight, or the folder is marked by a sweep that could not end a process, `temp_list` and `temp_read` are refused in one line: the scan that removes files holding a secret's value has not run yet, or can no longer be trusted. The scan also removes an entry named by a secret's value.
  - **Owner.** The tools belong to the `agent` feature and are live while it is; they name no other feature.
  - **The Writer block carries no sentence**: the tools' descriptions, `files=` and the two skills say it.
  - **The base branch never gave the path to the agent** (no working-folder entry, no rule): the "remove" step of the plan was already true; only the texts changed.
- Open, for the maintainer:
  - **OpenCode gets text only.** Its tool results carry text and file links, no inline bytes, so an image or other binary file comes back there as one line with its type and size; Claude gets the image and the bytes. Carrying them needs a probe of what OpenCode accepts.
  - **A full folder (2 GiB) can only be emptied by closing the chat**: there is no delete tool and a run is refused at the cap.

## Addendum (2026-12-20): the socket frame is 1 MiB MessagePack

The "1 MiB line" of the 2026-12-18 bounds above is now a length-prefixed MessagePack frame of at most 1 MiB (`ipc::protocol::MAX_MESSAGE_BYTES`), per ADR [2026-12-20](2026-12-20-move-the-cli-to-app-socket-to-length-prefixed-messagepack-with-one-typed-command-framework.md).
