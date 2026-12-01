---
status: accepted
date: 2026-12-01
decision-makers: Writer maintainers (decided with the maintainer, 2026-12-01)
---

# One rename for every rename: `relocate` moves every vault file and folder and rewrites the links in every note, chats included

Spec: [`SPECs/filename-links-and-rename-spec.md`](../../SPECs/filename-links-and-rename-spec.md), [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) ("Automatic chat titles", "Apply"). Supersedes in part: [Branch a chat from a summary ...](2026-12-01-branch-a-chat-from-a-summary-linked-by-a-frontmatter-wiki-link-and-index-chat-links.md) (its context line that `relocate/` needs the index and refuses hidden names, its option F, and its rule that chat notes are never referrers of a rewrite). Builds on [links resolve by file name and rename rewrites links through one Rust function](2026-11-16-links-resolve-by-file-name-and-rename-rewrites-links-through-one-rust-function.md).

## Context and Problem Statement

Maintainer bug report: "Chat rename is bugged for opencode, when the writer restart it still trying to go to the old chat and not the renamed one, even for the links", then: "The CLI has a rename that is supposed to already do this to rename link, etc ... like obsidian, we should keep the same and DRY it. Basically any rename should do that."

A chat's file name follows its title (a bare `fs::rename`), so a rename left every note linking to the chat broken and the editor tab on the old path. More generally several paths renamed vault files on their own: the sidebar's folder rename and the Obsidian host's vault rename (`rename_entry`), a project's archive (a folder move), and the chat rename; only a file rename in the sidebar and `writer move` rewrote links.

## Considered Options

- A. **Chosen**: one function, `relocate::move_path` (plan and apply, the code behind `writer move`), for every rename and move of a vault file or folder; the links to what moves are rewritten in every note when the index is ready, the move is done alone when it is not. The chat store stays Tauri-free: its rename is a `Writes::rename` the glue overrides.
- B. A link rewriter inside `chat_store` and another for folders. Rejected: a second and third rewriter.
- C. Keep chat notes out of every rewrite (the branching ADR's rule). Rejected by the maintainer: Obsidian parity, a chat is a note.

## Decision Outcome

Chosen: **A**.

- The paths that rename now all go through `relocate::move_path`: the sidebar (files and folders), the Obsidian host's vault rename and `fileManager.renameFile`, a chat's rename (automatic, regenerated, user), a project's archive and unarchive (a folder), and `writer move` (plan and apply). The Tauri command `rename_entry` is gone. `relocate::rename_inventory_tests` fails when any other code calls `fs::rename`, unless it is listed as renaming a file no link can point at (atomic writes, app data, a drop's staging).
- `relocate` moves folders too: every indexed file under the folder is one move, path links and relative links follow.
- Links are rewritten in every note, chat notes included (and the chat's own links to itself). `branched-from` of a child follows through the same rewrite, so `relink_children` is gone.
- A chat note rewritten while open in the pane is an outside change: the watcher reports it (referrers are not marked as Writer's own writes) and a quiet pane takes the rewritten messages, so its next save does not put the old link back. A pane that runs a turn or has a save pending keeps its own text.
- Before the index is ready the move is done alone and the links stay (identity of a chat is its id).

### Consequences

Good: one rename, one rewriter, Obsidian's behaviour everywhere; links to a chat survive its rename. Bad: a referrer edited between plan and apply fails the move (no retry; for a chat the title is new and the slug old, which is safe); a running chat's transcript text keeps the old link until its next quiet moment.
