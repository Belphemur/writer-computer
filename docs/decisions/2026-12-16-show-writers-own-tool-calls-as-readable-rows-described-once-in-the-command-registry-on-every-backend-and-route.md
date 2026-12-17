---
status: accepted
date: 2026-12-16
decision-makers: Writer maintainers
---

# Show Writer's own tool calls as readable rows, described once in the command registry, on every backend and route

## Context and Problem Statement

An agent in Writer's pane calls Writer's own commands (`skill_run`, `run_python`, `skill_update`, `search`, `read`, `property:set`…): as MCP tools served in-process to Claude (ADR 2026-12-15), as plugin tools to OpenCode (`writer_<tool>`), or through the chat's shell (`writer <command> key=value…`, the fallback route).

On 2026-12-16 the maintainer showed what a `skill_run` call looks like in the transcript: a row titled "Used mcp__writer__skill_run", its input as raw JSON (the script's arguments a JSON array escaped inside a JSON string), and its output as raw text ending with an internal line, `writer-skill {"status":"ran","tool":"skill_run",…}`. Their request: Writer knows these are its own tools, so show which tool was called, with what, and the result, properly; "for both agents again, not just Claude".

What exists today:

- `apps/desktop/shared/agent-tools/writer-mcp.json` classifies Writer's commands for the web by three hand-written regular expressions (search, read, `run_python`). Every other command falls to the generic row. It is a second, partial list of the commands, beside the registry.
- Each backend's tool table says how it spells a Writer tool (`mcp.serverPrefix`: `mcp__{server}__` for Claude, `{server}_` for OpenCode), read by `features/agent/web/lib/tool-kinds.ts`.
- The one list of commands is the Rust registry (`cli/registry.rs`, `CommandSpec` and `ParamSpec`, each feature contributing its own through `Feature::cli_commands`). It already drives the MCP tool list, the help, the shell forms (`agent/tool_route.rs`) and the tool schemas. It says nothing about how a call reads to a person.
- A shell call of a Writer command is a plain shell row showing its command line.
- The skills tools end their result with a marker line (`writer-skill …`, `features/skills/rust/outcome.rs`, web twin `features/skills/web/lib/outcome.ts`, pinned by `shared/skill-outcome-vectors.json`); the generic row prints it as text.
- A run's result text is `pysandbox::Report::render` (`exit 0 (0.9 s)`, `--- stdout ---`, `--- stderr ---`, `--- vault writes ---`).

## Decision Drivers

- The person reads what the agent did with Writer at a glance: the tool, its main argument, the outcome.
- One description of a command: the registry. Adding a command makes it readable with no second file to edit (DRY, `docs/consolidation.md`).
- The same row whatever the backend and whatever the route (tool or shell).
- Shared code names no backend's tool; the web has no branch on a backend.
- The grammar of `writer key=value` lives in the CLI's parser only.
- Internal protocol text (marker lines, call ids) is not shown as content.
- What the agent sent and received stays reachable, exactly.
- A reopened chat reads like the live one.

## Considered Options

- **A. The registry describes each command for display; a generated table feeds the web; one Writer row renders it.**
- **B. Extend the hand-written `writer-mcp.json` classes** to cover more commands.
- **C. A bespoke React row per tool** (`skill_run` row, `run_python` row…).

## Decision Outcome

Chosen option: **A**. B keeps two lists of the commands that drift. C is a per-case branch per tool, and the next command gets no row.

### 1. The registry describes a call (Rust, the one source)

- `CommandSpec` gains what a row needs: `kind` (the web's existing kinds: search, read, execute, edit, other), the words `past` / `present` / `noun`, and `title`: the ordered parameter names whose values make the row's title. A command that does not set them gets them by rule from what it already declares (`writes`, `group`, its first required parameter), so every command is readable; a test lists the commands that rely on the rule.
- `ParamSpec` gains `show`: how its value reads (`text`, `path`, `code` with a language, `json`, `list`, `flag`, `secret-name`), and `hidden` for a value that is plumbing (a session or call id). A `verbatim` parameter defaults to `code` or `text`, a `literal` one to `json` when it parses.
- One generated file, `apps/desktop/shared/agent-tools/writer-commands.json`: the commands in force with these facts, written by `WRITER_UPDATE_TOOLS=1 cargo test writer_commands` and pinned by a test that fails when it is stale (the pattern of the `tauri-specta` bindings and the goldens). Each entry is keyed by the command's name and carries its tool name from the one function that makes it (`cli::mcp::tool_name`, `property:set` → `property_set`), so the web never derives one from the other; a command that is not offered as a tool is in the table with no tool name (it can still be a shell call). `writer-mcp.json` and its regular expressions are deleted: `tool-kinds.ts` reads the generated table, and the Rust readers of the classes (`agent/tool_table.rs`'s Writer kind, OpenCode's plan-mode rule in `features/opencode/rust/modes.rs`) read the registry's `kind` directly. Features' commands are in it through `Feature::cli_commands`; a feature that is off still has its commands described (a past call must still read).

### 2. One fact says "this call is a Writer command"

The row needs `{ command, args }`. It comes from one of two places, and the web treats them alike:

- **A tool call.** The backend's table already says how it spells Writer's tools (`mcp.serverPrefix`). The tool name is what follows the prefix, the generated table gives its command, the args are the call's input. This is today's lookup, kept.
- **A shell call.** Rust decides, in the shared runner, for any backend: a call whose tool has the role `shell` and whose command line is exactly one `writer <command> key=value…` (with the stdin form `key=- <<'EOF' … EOF` for the command's stdin parameter) is recognised and the tool-call event carries `writer_call: { command, args }`. The recogniser is the inverse of what Writer itself tells the agent to type (`tool_route::shell_form`), not a shell: it splits words with plain, single-quoted and double-quoted forms only (a small Tauri-free function beside `tool_route.rs`; no new crate), takes the one heredoc of the command's stdin parameter, then hands the words to the CLI's argument parser (`cli/args.rs`) and checks them against the command's `ParamSpec`s. A round-trip test renders every command's shell forms with sample values and reads them back. Anything else (a pipe, `&&`, `;`, a redirect to a file, a variable or substitution, a backslash escape outside quotes, a second command, an unknown command or parameter) is not a Writer call and stays a shell row. The web never parses a command line.
- The tag is set where the call's input is complete (not on a partial streamed input), once, at the point every backend's tool calls pass on their way to the web.
- The chat note keeps `writer_call` with the tool row, so a reopened chat shows the same row. A backend whose reopened history does not come from the note must pass the same tagging point; a test per backend reopens a chat and compares the rows.
- The shell route prints the same result text as the tool returns (one handler, `cli::mcp::handle_in_band` / the CLI command), so the result readers below serve both; a test compares the two texts for a run.

### 3. The Writer row (web, one component)

- **Title:** the command's `past` or `present` words and its title values: "Ran skill jira-api · scripts/jira.py", "Ran Python", "Updated skill jira-api", "Searched \"city launches\"", "Set status on Projects/Plan.md". The raw tool name (`mcp__writer__skill_run`) is not shown.
- **Arguments:** each given parameter as a labelled field, read by its `show`: a path as a link (the link-activation rules), code in the code block with its language, a list as items, a flag as a word, JSON pretty-printed. A value that is JSON inside a string (a `json` parameter, `skill_run`'s `args`) is decoded once and shown as its items, not as escaped text. Hidden parameters are not shown. Long values are clamped with "Show all".
- **Result, generic:** the output text, in the output block, without marker lines.
- **Result of a run** (`run_python`, `skill_run`, a `skill_update` script): how it ended (exit code or "timed out", the time), then "Output" (stdout), "Errors" (stderr) and "Vault changes" as sections, an empty one omitted. The sections are read from `Report::render`'s text by one web reader pinned to the Rust renderer by shared vectors (`shared/run-report-vectors.json`); a text that does not parse is shown as generic output, never guessed. A script can print `--- stderr ---` or a marker-looking line itself: the reader follows the renderer's order from the first line (status, then the sections in their fixed order), so such a line inside a section stays that section's text, and Raw always shows the truth. Nothing a row shows is used for a decision; approvals and outcomes keep their own channels.
- **Marker lines** are owned by their feature (`features/skills/web/lib/outcome.ts` today). A marker registry on the web (one entry per marker: its prefix, its reader, what it adds to the row) takes them out of the shown text by the reader's own position rule (for the skills marker: the last marker line, as `outcome.rs` and `outcome.ts` already agree), never every line that starts with the prefix, and turns their facts into the row's footer: for the skills marker, the place, the files run and the secrets handed over by name. The skills cards keep reading the same `Outcome`.
- **A refusal or an error** (the tool's outcome is not ok) shows the message as the result, with the row's error state as today.
- **Raw.** The opened row has a quiet "Raw" toggle that shows the exact input JSON (or the command line, for a shell call) and the full output text, markers included.
- **Groups.** A folded group of rows counts Writer calls with the registry's nouns ("3 skill runs, 2 searches") through the existing counting path.
- The row is used wherever a tool row is: the main transcript and inside a sub-agent's block.
- Approval cards (skill run, Python run, folder grant, skill review) are unchanged and stay where they are.

### 4. One owner for each fact (DRY, then SOLID, then KISS)

| Fact                                                         | Its one home                                   | Everything else                                           |
| ------------------------------------------------------------ | ---------------------------------------------- | --------------------------------------------------------- |
| Which commands exist, their parameters, and how a call reads | the Rust registry (`CommandSpec`, `ParamSpec`) | the generated `writer-commands.json`; no hand-kept list   |
| How a backend spells a Writer tool                           | its tool table (`mcp.serverPrefix`)            | no backend name in the row                                |
| The `writer key=value` grammar                               | the CLI's parser                               | Rust tags a shell call; the web never parses one          |
| A run report's text shape                                    | `Report::render`                               | one web reader, pinned by shared vectors                  |
| A marker line's shape                                        | the feature that writes it, with its vectors   | the marker registry calls its reader                      |
| How a value of a kind is shown                               | one field component per `show` kind            | the row maps parameters to them; no per-command component |

- **No branch on a tool name or a backend** in the row. A command that needs something the kinds cannot say gets a new `show` kind or a marker entry, not an `if (command === …)`.
- **Open for the next command:** one `CommandSpec` entry, and the generated file follows. **For the next backend:** its table's `mcp.serverPrefix` and a `shell` role.
- **Nothing speculative:** no row for other MCP servers' tools, no per-tool settings, no new store. The generic tool row is unchanged for everything that is not Writer's.
- **Reuse:** the existing code block, link activation, clamp ("Show all") and counting path. If the report card of the sub-agent ADR (same date) lands a clamp piece first, this uses it.

### Non-goals

- Tools of other MCP servers, and the backends' own tools (Bash, Read, Edit…), keep their rows.
- No change to what a tool returns to the agent, to the marker lines, or to the approval cards.
- No structured result channel beside the text (the text and its markers stay the contract on every route).
- No editing or re-running a call from the row.

### Consequences

- Good: every Writer call reads as what it did, on Claude and OpenCode, by tool or by shell, live or reopened.
- Good: one list of commands; `writer-mcp.json`'s regular expressions go away.
- Good: a new command is readable from its registry entry.
- Bad: `CommandSpec` and `ParamSpec` grow display fields; every existing command must be looked at once (the rule covers the rest, and the test lists them).
- Bad: the run report's text now has a reader on the web; the shared vectors must be kept with `Report::render`.
- Neutral: a generated file is checked in and has an update command, like the bindings.

## Implementation Plan

- **Affected paths**
  - `apps/desktop/src-tauri/src/cli/registry.rs` (`CommandSpec`, `ParamSpec`, the `cmd!` macro, the default rule), each `features/*/rust/cli.rs` and core command that sets its words or `show` kinds.
  - A Tauri-free generator and its drift test (next to `cli/mcp.rs`), writing `apps/desktop/shared/agent-tools/writer-commands.json`; delete `shared/agent-tools/writer-mcp.json`.
  - `apps/desktop/src-tauri/src/agent/events.rs` (the tool-call event's `writer_call`), the shared runner where a `shell`-role call's input is seen, using the CLI parser (`cli/args.rs`, `agent/tool_route.rs` for the stdin form); goldens.
  - `apps/desktop/features/opencode/`: nothing but tests, unless its shell tool's input shape needs its table to name the command-line key (it does so through its table, as Claude's does).
  - `apps/desktop/features/agent/web/lib/tool-kinds.ts` (read the generated table), a new `lib/writer-call.ts` (the one function that returns a call's `{command, args, spec}` from a block), `components/tool-row.tsx` (hands a Writer call to the Writer row), a new `components/writer-row.tsx` with the field components, `lib/run-report.ts` (the reader) and the marker registry.
  - `apps/desktop/shared/run-report-vectors.json`, read by a Rust test over `Report::render` and by the web reader's test.
  - `features/skills/web/lib/outcome.ts` registers its marker; the skills cards keep using it.
  - The chat note (`features/agent/web/lib/chat-note.ts`, `chat-from-note.ts`): `writer_call` on a tool row.
  - Specs: `SPECs/native-agent-spec.md` (tool rows), `SPECs/writer-cli-spec.md` (the registry's display fields and the generated file), `SPECs/opencode-backend-spec.md` (A11, the tool table).
- **Patterns to follow**: the registry as the list of commands; generated shared files with a drift test; shared vectors for a Rust and TypeScript twin; the tool table for anything a backend spells; `docs/design.md` (terse UI text, links, one scroller).
- **Patterns to avoid**: a regular expression or a switch over command names on the web; parsing a shell command line in TypeScript; a component per tool; printing a marker line as content; a backend name in shared code.
- **Tests**
  - Rust: every command has a kind, words and a title; the generated file is current; `writer_call` is set for the exact shell form (with and without the stdin heredoc) and not for a pipe, `&&`, a redirect, a variable, two commands or an unknown command; the same for OpenCode's shell tool; the run-report vectors match `Report::render`.
  - Web: a `skill_run` tool call for Claude's spelling and for OpenCode's renders the same title and fields; the `args` JSON-in-a-string is shown as items; a shell call with `writer_call` renders the same row; the marker line is not in the shown output and its facts are in the footer; a marker-looking line and a `--- stderr ---` line printed by the script stay in the output; the run sections; a failed run; a refusal; the Raw toggle shows the exact input and output; a hidden parameter is not shown; an unknown command of Writer's prefix falls back to the generic row; the group count; a note round trip keeps the row.

## Verification

- [ ] In a Claude chat, a `skill_run` call reads "Ran skill <name> · <script>", its arguments as fields, its result as exit state, output and errors, with no `writer-skill` line and no raw tool name.
- [ ] The same call in an OpenCode chat reads the same.
- [ ] The same command run through the chat's shell (`writer skill_run …`) reads the same; a piped or chained command stays a shell row.
- [ ] `run_python`, `skill_update` (with `code` and with `edits`), `search`, `read` and one write command each read as designed.
- [ ] "Raw" shows the exact input and the full output.
- [ ] Reopening the chat shows the same rows.
- [ ] Adding a command to the registry (the fixture feature's, in a test) makes it appear in the generated table with a title, without touching the web.
- [ ] `cargo test`, `cargo clippy -D warnings`, `cargo fmt --check`, `vp check`, `vp test run` pass; the boundary tests find no backend tool name in shared code.

## More Information

- Decided with the maintainer on 2026-12-16: every Writer command, from the registry; the shell route shows the same row; a Raw toggle keeps the exact input and output reachable; both backends.
- Related: ADR [`2026-12-15-serve-writers-tools-to-claude-in-process-…`](2026-12-15-serve-writers-tools-to-claude-in-process-over-the-chats-stream-json-channel.md), ADR [`2026-11-23-add-opencode-as-an-agent-backend-…`](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md), ADR [`2026-12-16-show-a-sub-agents-report-as-a-rendered-card-…`](2026-12-16-show-a-sub-agents-report-as-a-rendered-card-at-the-top-of-its-block-from-the-runs-hand-back-on-every-backend.md) (same pane, shared clamp), specs `SPECs/native-agent-spec.md`, `SPECs/writer-cli-spec.md`, `SPECs/opencode-backend-spec.md`.
- 2026-12-17, from the implementation and its review (the code is the rule where this record differs):
  - The shell recogniser and its tag already existed (`agent/shell_writer.rs`, the event field `writer_command`); they were extended, and the field keeps that name instead of `writer_call`. A call is tagged only when the shell tool's input has no key beyond those its backend's table declares inert (`args.inert`), and only with plain spaces and tabs between words; `vault=` is carried and shown.
  - The pane shows no "Vault changes" section (this replaces what section 3 says of it). A script can print `Report::render`'s `--- vault writes ---` block line for line, and no fact the app holds reaches the row on every route (the shell route carries only text), so that block stays the text of the section it follows. One limit remains: a `--- stderr ---` a script prints once, with no real stderr, reads as the Errors section; it only relabels the script's own text and claims nothing about the app. A header printed twice is plain output, and Raw always shows the exact output (pinned in `shared/run-report-vectors.json`).
  - A marker line is honoured only for the commands of the feature that owns it, never for `run_python`, whose output a script controls. Every skill tool's result, a failed run's included, ends with the app's own marker, so the last-marker rule never reads a script's.
  - The permission card of a Writer tool reads exactly as before this change (its kind and argument are pinned against the former classes); a tagged shell call refuses an unquoted `~` and any spacing but space and tab.
  - Show kinds: `query` and `note` were added; flags are a row from the command's flags, not a kind. Title values are joined with " · ". Writer's write commands have the kind `edit` on both routes (icon and sub-agent counts); no permission, plan-mode or Changes behaviour reads it (a test pins the read tools to the former set).
  - From the bot review on the pull request, 2026-12-17: a run that ends with an error still shows its report (ending, output, errors) in the row's error state; only text that is no report shows as the message (this narrows the "refusal or error" line of section 3). A truncated result shows as it came, with no facts read from a marker. A call that only previews (`dry-run`, `check`) has its own words in the registry (`Row::previews`), a call whose card still waits reads in its present words, and a field links the file the command opens (`ParamSpec::suffixes`, one rule `registry::with_suffix` used by the commands themselves), resolved from the vault root as the command does.
