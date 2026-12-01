---
status: accepted
date: 2026-12-01
decision-makers: Writer maintainers
---

# Branch a chat from a summary linked by a front matter wiki link, and index chat notes as their own file kind

Spec: [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) ("Chat branching") and [`SPECs/search-spec.md`](../../SPECs/search-spec.md) ("File kinds", the `chat` kind). Related: [chats as notes in a hidden folder](2026-11-17-store-agent-chats-as-markdown-notes-in-a-hidden-chats-folder-under-the-project.md) (this decision amends its "no index change"), [OpenCode backend](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md) (the harness chip), [selection as message context](2026-11-30-send-the-editors-selection-to-the-agent-as-message-context.md) and [drag as a pinned selection](2026-11-30-drag-editor-text-into-the-agent-chat-as-a-pinned-selection.md) (the quote chip), [the note graph](2026-11-17-represent-the-note-graph-as-one-typed-edge-table-in-the-vault-index.md), [file kinds](2026-11-18-let-features-contribute-file-kinds-and-text-extractors-to-search.md).

> Note 2026-12-01: the context line that `relocate/` needs the index and refuses hidden names, option F, and the rule that chat notes are never referrers of a rewrite are superseded in part by [One rename for every rename ...](2026-12-01-one-rename-for-every-rename-through-relocate-links-rewritten-in-every-note-chats-included.md); the rest of this ADR stands.

## Context and Problem Statement

The maintainer (2026-12-01): "be able to switch agent, right now we only made it start a new chat when wanting to switch, we should instead ask the current agent to write a full summary of the session, clear work done, and then create a new chat from the summary and keep on our memory that we branched from this chat"; "we should be able to branch a chat and be sure the branching stays connected and that we can see when and where we branched, the parent and child keeping relationship to each other"; "for the search we can have a section for just the chat, by default they don't show in all results".

Today the locked harness chip offers "New chat with <product>", which loses the work. A chat note lives in a hidden folder (`<project>/.chats/`, `<vault>/.writer/chats/`) that the index, watcher, tree and Quick Open skip, so a relationship between two chats has nowhere to be seen by the graph, backlinks or search.

Facts checked in the code:

- A chat's identity is its `writer-chat-id`, but its **file name is not stable**: `chat_store::rename_file_to_title` gives the file the slug of every new title (`YYYY-MM-DD-HHmm-<slug>-<id8>.md`). Links resolve by file name (`index/resolve.rs`, [filename links](2026-11-16-links-resolve-by-file-name-and-rename-rewrites-links-through-one-rust-function.md)), and `relocate/` needs the index and refuses hidden names, so it cannot rewrite them.
- `title.rs` already runs a one-shot side call per backend behind the `TitleAsker` trait (`claude -p`, a throwaway OpenCode session on the title agent), applied to any chat from its note, no live session needed.
- The capped replay (`chat_store::replay_seed`) already turns a note into text for a resumed session.
- Every kind of file is a registry entry (`index/kinds.rs`); `code_files` is the one visibility seam; frontmatter links are `property` edges labelled with their key (`index/note.rs`, `edges.rs`).

## Decision Drivers

- The link must be a real front matter property that the graph and backlinks see, and the child alone stores it (one source of truth; children are derived).
- The summary must come from the agent the chat talked to, for both backends, with no Claude- or OpenCode-specific code in shared code.
- The parent's transcript must stay clean, and branching must work for a chat that is not open or has no live session.
- DRY > SOLID > KISS: reuse the title call, the replay, the quote chip, the file-kind registry, the visibility seam and `link-activation`.
- Chats must not leak into the file tree, Quick Open, the default search, Bases or the property, tag and task listings. Only the graph, backlinks and the Chats search scope see them.
- Privacy: nothing about a chat's text in logs.

## Considered Options

The summary call:

- A. **Chosen**: a one-shot side request (the `TitleAsker` family), run on the chat's own backend, from the chat note.
- B. A turn marked hidden in the live session. Rejected: it needs a live (or resumed) session, so a chat opened from History would be spawned just to branch; it writes the request and the answer into the CLI's and the server's own transcript, so the agent remembers them and a later resume replays them (the parent's context is polluted even when Writer hides the card); it competes with a running turn; and "hidden" needs a flag through the event stream, the reducer, the note and both transports.

The link:

- C. **Chosen**: the child stores `branched-from: "[[<parent file name>]]"` plus an id and a branch point; the one renaming function keeps the link in step.
- D. Link by chat id only, no wiki link. Rejected: the graph and backlinks only see wiki links in properties.
- E. Freeze a chat's file name after creation. Rejected: loses the readable slug that Reveal and the file system show, and changes an accepted behaviour for every chat to serve branched ones.
- F. Rewrite through `relocate/`. Rejected: it needs the index, refuses hidden names, and `chat_store` is Tauri-free and index-free.

Indexing:

- G. **Chosen**: chat notes become the file kind `chat` in the registry, found by a path rule behind the `code_files` seam, indexed for their file row, their links (edges) and their text only, and `scoped` (found only by kind).
- H. A second walker or table for chats. Rejected: a second seam, and edges need `files` rows.
- I. Index chats like notes. Rejected: their `writer-chat-*` properties, tags (`> context: #x`), tasks and headings would pollute every property, tag, task and Bases listing.

## Decision Outcome

Chosen: **A, C, G**, with the user's UX decisions (2026-12-01):

1. **Where a branch starts.** "Branch" in a chat's menu (the History row menu and the tab's right-click menu) and choosing another agent on the locked harness chip (replacing "New chat with <product>") summarize the whole chat. "Branch from here" is on every message, in its menu: on a user message it summarizes through that message (its answer left out), on an assistant message through the end of that message. Every Branch item is disabled while a summary is being written.
2. **The summary.** The current chat's agent writes it (goal, decisions, work done, files changed, open items) as a one-shot side request from the saved chat note, all candidate models within one overall deadline. OpenCode runs it on its own hidden `writer-handoff` agent (deny-all, the neutral handoff prompt), a sibling of its title agent. It lands in the new chat's composer as an editable quote chip (a new context ref, `branch-summary`, drawn like the pinned-selection chip; clicking it opens an inline editor). The user reads, edits, adds an instruction, sends. If the agent cannot answer (no program, backend off, rate limit, error, timeout) Writer uses the capped replay of the note instead and **says so visibly**: the chip reads "Replay of <title> (no summary)".
3. **The link.** Front matter of the child:
   ```yaml
   branched-from: "[[2026-12-01-0912-plan-the-review-ab12cd34]]" # the graph property: the parent's file name
   writer-chat-parent: 7c1e... # the parent's chat id: its identity
   writer-chat-branch-message: m3 # the message it branched after (a whole-chat branch records the last one)
   writer-chat-branched-at: 1796130000000 # epoch ms
   ```
   The parent stores nothing; its children are derived (the History list from `writer-chat-parent` over the chats it already lists; the graph and backlinks from the `branched-from` edges). Rust is the only writer of `branched-from`: the pane sends only `writer-chat-parent`, `chat_store::save` sets the link from the parent's current file name (so a parent renamed before the child's first save is right), and a rename rewrites it in every child (found by `writer-chat-parent`, a bounded scan of the chats folders, no index) after the write lock is released, taking the lock per child; the id is what opens a chat. A resumed branched chat's replay keeps the summary as a fixed preamble.
4. **Showing it.** The child shows "Branched from <parent title> · <date>" at the top of its transcript; the parent shows "Branched → <child title>" at the exact branch point (after the message, or at the end); History nests children under their parent. Each is a link to the other chat through `link-activation.ts` (a click, a middle click and Cmd/Ctrl+click open a tab), through the `agent.chats` service.
5. **Indexing.** The `chat` kind: path rule `code_files::rel_is_chat_note` (a `.md` directly in a `.chats` folder whose parent folder is visible, or in `.writer/chats`: the one rule `chat_store::is_chat_note_path` now delegates to), a hidden-folder exception beside `.agents/skills`, never another dot folder. The walker, the watcher's index feed and `is_indexable_rel` ask the seam; the file tree, the sidebar and Quick Open still do not (they ask `rel_is_visible`, and the chat kind is `scoped`). Gated by the `agent` feature switch. The index writes a chat's file row, its edges (frontmatter and body links: chat-to-chat, chat-to-note) and its text, and none of its props, tags, tasks, headings or fields. A kind marked `scoped` is excluded from Quick Open, the default search (All), the file listing, folders, orphans and Bases, and found with `kind:chat` or the **Chats** chip of the search palette (not offered in Quick Open); a hit opens the chat in the pane through the new `searchHitOpeners` contribution point (keyed by kind id, core names no feature), not the editor. The kind is a registry entry end to end: `path_rule` (`owns`, `leads_to`) and `index_as` (`LinksAndText(keys)`) on `FileKind`, so the visibility seam, the walker and the watcher name no kind. A chat's edges skip its own `assets/` files, its `writer:*` comment lines are not searchable text, and the unresolved-links list, isolated notes, graph statistics and the `relocate` rewrite of renames, moves and retitles leave chat notes out.

### Consequences

- Good: the relationship is visible to the graph and backlinks with no new table, survives every rename and move, and needs no write to the parent.
- Good: the summary works for any chat, either backend, with the title call's failure handling, and never touches the parent's transcript or the agent's memory of it.
- Good: chats become searchable in their own scope with the existing ranking, without leaking into other surfaces.
- Bad: the side request sees the saved note (capped), not the session's inner state; tool trails and changed-file paths stand in for it. Mitigation: the user edits the chip before sending.
- Bad: two stored fields name the parent (the link for the graph, the id for identity). Mitigation: one function keeps them in step.
- Bad: `TitleAsker` now serves a second purpose; its name is kept (a rename would touch both backends for no behaviour).
- Neutral: this amends the 2026-11-17 chats ADR ("zero changes to the vault index"): chats are indexed as a scoped kind; their visibility everywhere else is unchanged. Obsidian Sync users still do not get hidden folders.

## Implementation Plan

- **Affected paths**: `src-tauri/src/code_files.rs` (chat path rule, `rel_is_indexed_with`), `index/kinds.rs` (`chat` kind, `scoped`, `kind_of_path`, `unscoped_sql`), `index/paths.rs`, `index/build.rs` (walker, `process_file` reduces a chat note), `index/{names,search,query,bases_source}.rs` (exclusions), `watcher.rs` (index-only feed for `.chats`), `agent/chat_store.rs` (meta fields, relink on rename, summary input, `replay_of`), `agent/branch.rs` (new, Tauri-free: prompt, call, fallback), `agent/title.rs` (`TitleAsker::ask_text`), `agent/events.rs` (`ContextRef::BranchSummary`, `ChatSummary` fields), `agent/session.rs`, `features/opencode/rust/driver.rs` (`ask_text`), `features/agent/rust/commands/chats.rs` (`agent_branch_summary`, `agent_chat_by_path`), `features/agent/feature.json`, generated `bindings.ts`; web: `features/agent/web/` (`lib/chat-note.ts`, `lib/chat-persist.ts`, `lib/chat-from-note.ts`, `lib/context-text.ts`, `lib/branch.ts`, `stores/agent-store.ts`, `components/{backend-chip,history-list,chat-tabs,user-turn-card,transcript,context-chips,branch-summary-editor}.tsx`, `service.ts`, `api.ts`), `src/components/command-palette/` (Chats chip, hit opens the chat), `src/lib/content-search.ts`.
- **Patterns to follow**: the `agent_regenerate_title` command and `TitleAsker` for the call; `replay_seed` for the cap; `patch::set_property` for front matter edits; the kind registry and `code_files` seam for indexing; `linkHandlers` for every link.
- **Patterns to avoid**: a hidden turn; a second walker; a Claude- or OpenCode-specific branch in shared code; a children list stored on the parent; logging any chat text or path.

## Verification

- [ ] Rust: the parent front matter round trip; a branch at message N records N; the rename relinks the children; the children are the parent's backlinks; chat edges in the graph; chats out of default search, in `kind:chat`; out of Quick Open, the listing and the tree; `.obsidian`, `.git` and another dot folder still skipped; the summary falls back to the replay when the agent fails.
- [ ] Web: Branch and Branch from here open a chat with the summary chip; another agent on a locked chip branches; the parent marker sits at the right message and the child header shows; the links click (middle click opens a tab); History nests; the Chats chip.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`.
- [ ] A real window: the chip editor, the marker look, a branch with each backend, the graph with chat nodes.

## More Information

- The graph shows chat nodes and edges by default (the maintainer asked for them); a graph filter for the `chat` kind is a follow-up if it gets crowded.
- A project's chats are indexed while the project folder is visible; a chat in a hidden folder never is.

### Addendum (2026-12-01, decided with the user): the summary links what the chat worked on, and the new chat shows it as its first message

The maintainer: "the summary [should contain] proper links to notes that were worked or used, so new chat can easily get back the context"; "when the new chat tab get opened, we should see that summary as the first message, even if not sent yet with a clear prompt to say write a message to start the chat".

**Links (amends point 2, "The summary").**

- **Writer builds the list, not the agent.** `agent/branch.rs` derives the chat's notes from the note's own record, up to the branch point. It lists them as wiki links in a fixed `## Notes` section appended after the agent's text. The replay fallback gets the same section, so the links are right whichever way the summary was made. The groups, in this order:
  - `Changed`: the paths in each turn's `writer:changes`. Deleted files stay plain text, marked "(deleted)".
  - `Read`: the path arguments of tool calls whose role is `read` (reads one file's content, not a listing) in the backend's tool table (`shared/agent-tools/<backend>.json` through `tool_table.rs`). Shared code names no tool.
  - `Attached`: the notes in the user messages' context, i.e. @ mentions, context lines and the sources of pinned or inline quotes.
  - `Chat`: the parent chat note.
- **Dedup and caps.** A note appears once, in its first group. Each group is capped (`Changed` keeps `MAX_FILES`; `Read` and `Attached` have their own constants) and says "and N more" past the cap.
- **Link text.** It follows the vault's link rule: the file name, plus the folder only when the name is ambiguous. That is the same resolver as every other link (`index/resolve.rs`), never a hand-built path.
  - A file outside the vault or in a hidden folder is written as `code` text, not a link.
  - A file that is gone is dropped from `Read` and `Attached`.
- **The agent gets the same list.** It is given in its request, replacing today's "Files changed" list, with an instruction to cite those exact `[[links]]` in its prose. It must not invent other links.
- **Privacy.** Only paths leave the app, as the changed paths already did. No tool output and no contents.

**The first message (amends the "composer" part of point 2: the chip goes).**

- **A draft card, not a composer chip.** The new chat opens with the summary as the first item of its transcript, below the "Branched from <parent> · <date>" header. The card shows:
  - the tag "Not sent";
  - the summary as rendered Markdown, whose links open through `link-activation.ts`;
  - **Edit**, which opens the existing inline editor;
  - **×**, which drops the summary, though the chat stays branched;
  - for a replay, the amber line "Replay of <title> (no summary)".

  The composer is empty, with the placeholder "Write a message to start the chat". There is no chip, so the summary is never shown twice.

- **Opens at once.** Branch opens the tab right away. The card reads "Writing summary with <agent>…" until the summary arrives. The user can type meanwhile; Send waits for the summary.
- **If the summary call fails,** the card shows the replay as above. If even that cannot be made, it shows the error and a **Retry**.
- **On send,** the card becomes the first message's summary block, which is what the transcript shows today. The note and the `<references>` footer are unchanged: same `summaries` key, same text. The draft lives in the pane's state only, so closing an unsent tab writes nothing.
- **Shared rendering.** The card and the sent block are one component in two states.
- **Progress is visible (the maintainer: "more visible with some kind of progress bar happening or a spinner").** While the summary is written:
  - The card shows an indeterminate progress bar across its top edge.
  - It shows the line "Writing summary with <agent> · <n>s", the seconds since the branch started, so a slow provider is visibly alive.
  - It has a **Cancel**, which drops the call and leaves the chat with the replay card.
  - The new chat's tab shows the same spinner as a running turn.
  - The menu item that started it ("Branch", the harness chip, "Branch from here") shows a spinner on the parent until the summary arrives.

  The call reports no real progress, so there is no fake percentage. The bar respects `prefers-reduced-motion`, which pulses it instead of sliding it.
