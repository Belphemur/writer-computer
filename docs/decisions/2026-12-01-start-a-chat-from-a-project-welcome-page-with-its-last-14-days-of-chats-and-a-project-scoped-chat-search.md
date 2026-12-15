---
status: accepted
date: 2026-12-01
decision-makers: Writer maintainers
---

# Start a chat from a project welcome page with its last 14 days of chats and a project-scoped chat search

Spec: [`SPECs/native-agent-spec.md`](../../SPECs/native-agent-spec.md) "New chat page". Related ADRs:

- [chats as notes in a hidden folder under the project](2026-11-17-store-agent-chats-as-markdown-notes-in-a-hidden-chats-folder-under-the-project.md), for where a project's chats live;
- [chat branching and the `chat` file kind](2026-12-01-branch-a-chat-from-a-summary-linked-by-a-frontmatter-wiki-link-and-index-chat-links.md), for nesting and the scoped search kind;
- [links behave like browser links](../../SPECs/link-activation-spec.md).

## Context and Problem Statement

A new chat opens on an "Ask your agent" heading, one line of text and three fixed suggestions (`features/agent/web/components/empty-state.tsx`). The page does not say which project the chat starts in. Finding a past chat of that project means opening History. Searching chats by their text is possible only from the search palette's Chats chip, across the whole vault.

The maintainer, 2026-12-01, with a screenshot of Claude's start page:

> "it [should] look like claude but with some changes, we should be able to clearly see what project like You're starting a chat in PROJECT, Welcome … at the bottom a list of latest chat on that project and a way to search them and reopen specific one, for the search the search should rely on searching title and content of chat but only for that project."

Then:

> "since we can have A LOT OF CHATS, the button show all, should instead be the last 14 days"

And: "the search search all anyway". The search covers every chat of the project, not only the last 14 days.

## Decision Drivers

The engineering philosophy applies in its order, DRY > SOLID > KISS (`.agents/skills/engineering-philosophy/SKILL.md`). For this page that means:

- **DRY.** Each of these already exists once and is reused, never copied or re-implemented:
  - the composer;
  - History's chat row and its branch nesting;
  - the project picker;
  - the chat list data;
  - the chat search (`kind:chat` over the index);
  - `link-activation`;
  - the relative date formatter.

  The 14-day window is one named constant.

- **SOLID.** The page composes those pieces and owns only its layout. Project scope is the one search command's existing generic `folder` option, not a second search. It is not a filter applied in the web view after the fact.
- **KISS.** No new store when an existing selector answers the question. No new IPC command or search parameter when an existing one does.
- The feature boundary holds: everything lives in `features/agent/web/`, and core is reached only through contribution points and services.
- The page follows the rules in `docs/design.md`: one scroller per page, terse text, theme tokens.
- Chats can be very many, so the page never lists every chat.

## Considered Options

- **Layout.**
  - A1 (**chosen**): heading and composer centred together, like Claude's start page, with the recent list below. The composer docks at the bottom once the chat starts.
  - A2: composer docked at the bottom from the start. Rejected: the maintainer picked A1.
- **List.**
  - B1 (**chosen**): the project's chats active in the last 14 days.
  - B2: the latest 5 plus "Show all N". Rejected: "we can have a lot of chats".
- **Search.**
  - C1 (**chosen**): the existing chat search with its generic `folder` scope.
  - C2: a client-side scan of the chat notes. Rejected: it is a second search engine (DRY), and the web view would read many notes.
  - C3: History's title filter. Rejected: it matches titles only.
- **Project.**
  - D1 (**chosen**): the project name is a switcher chip.
  - D2: a plain label.
- **Hits.**
  - E1 (**chosen**): title plus a one-line snippet with the matched words highlighted.
  - E2: titles only.

## Decision Outcome

Chosen: **A1, B1, C1, D1, E1**.

1. **Heading.** "Welcome", then "You're starting a chat in" and the project chip. Without a project, the chip names the vault. The mark beside "Welcome" is an icon already in the app's icon set, in the accent colour, so no new dependency.
2. **Project chip.** The chip opens the project picker that already sets a new chat's project, with "No project" (the vault) as one choice. Choosing changes this chat's project, and the list and search follow.
3. **Composer.** The real composer component sits centred with the heading while the chat has no message. After the first send, it docks at the bottom as today. The page itself is the one scroller.
4. **Recent list.**
   - It shows the project's chats whose last activity is within `RECENT_CHAT_DAYS = 14` (one constant), newest first, built from the data History lists and drawn with History's row component.
   - Branched children are nested under their parent, and a running chat shows a dot.
   - Each row is a link through `link-activation`: a click opens the chat in the pane, and a middle click or Cmd/Ctrl+click opens a background tab.
   - With nothing in 14 days, the list shows: "No chats in the last 14 days. Search to find older ones."
   - There is no "Show all".
5. **Search.**
   - It covers the titles and full text of every chat of the project, at any age. It uses the existing search command with the `chat` kind and the command's existing generic **`folder`** scope (`SearchOptions.folder`, a prefix of vault-relative paths, default none): the project's `.chats` folder, or `.writer/chats` for the vault. The web builds the folder from shared data (`shared/chats-folders.json`, whose two folder names Rust pins too); Rust refuses a scope with a `.` or `..` segment. No new parameter was needed.
   - Queries are debounced, and a newer query cancels the older one, so stale results are dropped.
   - A hit shows its title and date. A match in the text adds a one-line snippet with the words highlighted.
   - Keys: ↑/↓ move, ↵ opens, Esc clears. A footer reads "N chats · ↑↓ to move · ↵ open".
   - No result shows "No chats match".
6. **When a part is unavailable (the maintainer: "the usual disabling of part of feature").** Search is core, not a switchable feature, so the page depends on the vault index being ready, and on the `chat` kind, which only exists while the `agent` feature is live.
   - **Index building, failed or stale.** The search box is disabled, with the index status as its placeholder: "Search is ready once the vault is indexed", or "Search is unavailable: the index failed", plus a link to Settings > Files & vault (the page that holds the Search category). The recent list still shows, because it comes from History's data, not the index. A scan that cannot finish emits `index:failed` (it carries the workspace identity, never the reason), which the existing file-watcher listener turns into `isIndexing: false` and `indexFailed: true` in the workspace store, so "indexing" no longer lasts forever; a failure wins over a build still marked running. The page re-enables when `index:complete` flips the store. It does not poll.
   - **`agent` feature off.** The page does not exist: the pane is the agent feature's. The `chat` kind and the palette's Chats chip already go away with it (branching ADR). A test pins that the folder scope finds nothing for a disabled kind.
   - **Owner.** The page asks one core hook, `useIndexReadiness` (over the workspace store's index flags), for readiness, and asks no service or feature internals. Core search never names the agent. The agent reaches search only through its existing client, which is the IPC wrapper of the one search command.
7. **Removed.** The three static suggestions. The missing-binary card and the demo-backend note stay.

### Consequences

- Good: the page says where a chat starts and lets the user change it before the first message.
- Good: past chats are one click or one query away, without listing thousands.
- Good: no new search engine, no new row component and no second composer.
- Neutral: History is unchanged. The page reuses its pieces.

## Implementation Plan

- **Affected paths:**
  - `features/agent/web/components/empty-state.tsx` (the page) and History's row and nesting pieces (`components/history-list.tsx`), shared and not copied;
  - the composer's placement in the pane;
  - the project picker used for a new chat;
  - the search command and its index query in `src-tauri/src/commands/search.rs` and `src-tauri/src/index/search.rs` (folder scope);
  - the TypeScript search client;
  - `SPECs/native-agent-spec.md` ("New chat page").
- **Patterns to follow:**
  - the `chat` kind's scoped search (`index/kinds.rs`);
  - the `folder` option's prefix match in `index/search.rs`, with its `.`/`..` refusal;
  - `link-activation` bindings for every row and hit;
  - existing History selectors for the list.
- **Patterns to avoid:**
  - a second composer or row component;
  - a client-side scan of chat notes;
  - a new store for data History already has;
  - a hard-coded 14 anywhere but the constant;
  - logging queries or chat text.

## Verification

- [ ] The heading names the project, or the vault without one. The chip switches the project, and the list and search follow.
- [ ] The list holds only chats active in the last 14 days, with nesting and the running dot. With none, the empty line shows.
- [ ] Rows and hits activate like links: a click opens in the pane, and a middle click or Cmd/Ctrl+click opens a background tab.
- [ ] The search finds a chat older than 14 days of this project, by its title and by its text, and none from another project. Stale results are dropped. Snippets are highlighted. ↑/↓/↵/Esc work, and so does "No chats match".
- [ ] A Rust test checks that the search command with a folder scope returns only chats under that folder, and that without one it behaves as before.
- [ ] The composer is centred before the first message and docked after. The page has one scroller.
- [ ] A failed scan emits `index:failed` (a Rust test), and the web store ends "indexing" and records the failure.
- [ ] While the index is building or failed, the search box is disabled with the status text and the recent list still shows. It re-enables on the index-ready event. A disabled `chat` kind finds nothing.
- [ ] The suggestions are gone. The binary card and the demo note still show.
- [ ] `vp check`, `vp test run`, `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` and `node scripts/check-adr.cjs --dir docs/decisions` all pass.

Superseded in part by [`2026-12-15-new-tab-link-opens-activate-and-navigate-back-returns-to-the-opener`](2026-12-15-new-tab-link-opens-activate-and-navigate-back-returns-to-the-opener.md) (2026-12-15): middle click and `Cmd`/`Ctrl`+click now open a new tab and show it, instead of a background tab.
