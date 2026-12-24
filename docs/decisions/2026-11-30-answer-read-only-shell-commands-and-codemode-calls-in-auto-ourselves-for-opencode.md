---
status: accepted
date: 2026-11-30
decision-makers: Writer maintainers, the user
---

# Answer read-only shell commands, and codemode calls in `auto`, ourselves for OpenCode

## Context and Problem Statement

The user (2026-11-30): "for opencode we should be sure that auto mode fully accept automatically calling code mode, and that we allow usual read terminal commands by default and that only action that will make change require to be added to allow list".

Today (ADR [2026-11-23](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md), amended 2026-11-24, spec [`SPECs/opencode-backend-spec.md`](../../SPECs/opencode-backend-spec.md) 8 and 10.9):

- Every OpenCode request that is not a read asks (`*: ask` in the agent's own rules). `auto` is accept-edits: confined vault edits are answered by Writer, and shell, web and everything an MCP tool does still ask.
- Codemode is on for Writer's `writer` MCP server. The model calls one `execute` tool with JavaScript. `execute` itself raises no permission; each inner call does, with `action: "writer_<tool>"`, `resources: ["*"]` and `source.id` = the `execute` call (captured, spec 4.7, fixtures `mcp-codemode`, `codemode-failures`). So in `auto` the user is asked for every inner call of a script, which makes `auto` pointless for any agent that uses Writer's tools.
- `ls`, `git status` and `cat` ask like `rm`. The card's "Always allow" offers prefix rules (`bash_rules.rs`), so a user builds up a list of reads by hand.
- Writer never writes a session-level allow: it beats a role's own deny and would loosen every sub-agent (spec 10.9). Accept-edits and "allow for this chat" are Writer's own `once` reply (`Policy::auto_allow`).

Decisions needed: how `auto` accepts codemode; what a read-only shell command is and who answers it; which modes it covers; whether Claude gets the same policy.

## Decision Drivers

- Only a command that changes something is a card, and only that goes through "Always allow".
- Fail closed: what is not understood asks. No shell trick (`;`, `$(...)`, a redirection, a flag) may turn a write into a read.
- DRY: one list of read-only programs and one classifier, data in `shared/` JSON.
- The rule "Writer never writes a session-level allow" stays unless something forces it.
- Plan's deny is enforced by the server today; that is worth keeping.

## Considered Options

Codemode in `auto`:

- A. Writer answers `once` for a request whose source is a codemode `execute` call.
- B. A session-level rule (`writer_*: allow`, or one allow per Writer tool).

Read-only shell:

- C. Writer answers `once` after classifying the whole command text.
- D. Allow rules in OpenCode (`shell: ls *: allow` and the like), as session or agent rules.
- E. Keep asking; only improve the proposed prefixes.

## Decision Outcome

Chosen: **A** and **C**.

1. **Auto accepts codemode, by Writer's own `once`.**
   - In `auto`, every request whose `source` is a call of the codemode tool (`Role::Codemode`, `execute`) is answered `once`, whatever the inner action. "Fully" is the user's word: no per-tool carve-out.
   - Whose: the chat's own session, and a sub-agent that may write (the same `may_write` as the worker rule). A read-only role never asks (its rules deny), and still would not be answered.
   - Only `auto`. Manual, accept-edits and `dontAsk` ask for each inner call; Plan keeps `execute` denied (D4 unchanged).
   - Direct shell, web fetch, web search and any call that is not an inner call of `execute` still ask in `auto`.
   - **The rule "Writer never writes a session-level allow" does not bend.** B is rejected: a session rule `writer_*: allow` would also apply to a read-only explorer below (a session-level allow beats the role's deny), and `execute` itself has no rule to set (its inner calls are the ones asked). A is local to the chat's request, keeps sub-agent roles as they are, and the policy test pins that `auto` has no session rule.
   - Mechanism: the transport adds `via` to the request the policy sees: the name the server gave the source call (`MapState::call_name`, the mapper already tracks every call's name from `session.tool.input.started`). A request whose call is unknown is not answered.

2. **A read-only shell command is answered by Writer, in every mode but Plan.**
   - One Tauri-free classifier, `agent/shell_readonly.rs::is_read_only(command, vault root)`, over the one list `apps/desktop/shared/shell-readonly.json` (programs, and per program the arguments that write or run something).
   - The command is split by `bash_rules::split` (the splitter of the prefix rules: `;`, `&&`, `||`, `|`, `&`, newlines, outside quotes, refusing `$(...)`, backticks, groups, heredocs and file redirections). It is read-only only when **every** segment is a listed bare program name with no denied argument, and every resource of the request passes.
   - Fails closed, beyond the splitter (review 2026-11-30): the one scanner of `bash_rules` records what each segment holds unquoted, and any `$` (also inside double quotes), `<`, `#`, `{`, `}` (brace expansion builds arguments no reader sees: `sort a {-o,b}`), `*`, `?` or `[` (a glob names paths no word does: `cat .*/.*/x`) asks; in single quotes they are text. A leading `VAR=value`, a program with a `/` in it, and any path that leaves the vault (an absolute path but the vault's own and `/dev/null`, `~`, a `..` component, also after `=` or after a short option's letter) ask. `cd` is not listed: a bare `cd` leaves the vault for the rest of the line. `git` takes only the listed subcommands, only `--no-pager` and `--no-optional-locks` before them, and `branch`/`tag`/`remote` only in their listing forms.
   - The whole command is classified: the transport gives the policy the input of the call that raised the request (`Ask.input`, by `source.id`, as for `via`), and both every resource and that command must read. A call whose input is not known is a card.
   - Not listed, so they ask: `sed` and `awk` (their scripts can write and run), `jq` (`env` reads the environment), `env`, `printenv` and `ps` (the server's password is in the environment and the process table, spec 10.9), `curl`, `xargs`, shells, interpreters, `tee`, `rm` and every other writer.
   - **Why Writer answers and not a rule (D):** a prefix glob such as `ls *` is matched against the command text, so `ls; rm x` or `ls $(rm x)` can match it; Writer can parse the whole command and fail closed. A session-level allow would also loosen sub-agents. So C cannot be bypassed by shell syntax, and D is rejected.
   - **Every mode but Plan, any asker (the chat and its linked sub-agents):** a read has no side effect, so no mode needs to withhold it. In Plan the server denies shell, so nothing is asked and Writer answers nothing there (the policy refuses it anyway).
   - **Plan does not gain read-only shell now.** It would need `shell: ask` in Plan and Writer rejecting every command that is not read-only, which turns a deny the server enforces into one Writer enforces: a missed ask, a failed reply or a parser gap would let a write through. Plan's reads are the tool table's `read`, `glob`, `grep` and Writer's own read tools. Revisit if the classifier proves itself and OpenCode offers a server-side way to allow by command.
   - Commands that change something still ask, with the card's "Always allow" prefix rules (`bash_rules.rs`) unchanged; the saved rule is OpenCode's own.

3. **Claude is unchanged by this ADR.** Claude Code applies its own read-only command allowance in the CLI and sends a `can_use_tool` request only for what it would ask about, so the card is already rare for reads there, and its `auto` mode is the CLI's. The classifier lives in neutral `agent/` code on purpose, so the runner can answer a backend-neutral shell request with the same list later (one policy, two backends) once the CLI's own behaviour is checked against it. Not done here because it changes a verified path and its goldens.

This partly supersedes item 4 of "Amended 2026-11-24 (later, decided with the user)" in [the OpenCode ADR](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md) (`auto` is accept-edits, shell and web ask) and A1's `auto` row: `auto` is accept-edits plus codemode, and a read-only shell command no longer asks in any mode. `dontAsk` stays manual. It extends [ADR 2026-11-17](2026-11-17-build-a-first-party-agent-pane-over-the-claude-clis-stream-json-protocol.md) (the prefix rules for what does ask) and leaves "Writer never writes a session-level allow" in force.

### Consequences

- Good: `auto` runs scripts of Writer's tools without a card; reads stay quiet in every mode; the "Always allow" list holds only what changes something.
- Good: one list and one classifier; a program or flag is one JSON edit and one table row of tests.
- Bad: `auto` runs every inner call, including `tools.opencode.*`, with no card. That is what the user asked for ("fully"); the Changes card still shows what changed.
- Bad: the list is a judgement. A missing program asks (safe); a listed program with an unknown writing flag would not. The table is small, flags are denied by prefix (`--out` is `--output`), and the test table has the bypasses.
- Bad: in `auto`, writes by any enabled MCP server routed through codemode (a `slack_send_message` in an `execute` script) run without a card.
- Bad: a nested repository's own git config can name programs that `git status` or `git diff` run (a fsmonitor or diff driver). Writer cannot write that config unasked (`.git` edits ask), but one that came with a clone applies. Accepted and documented; `--no-optional-locks` is only allowed as a global flag, no `-c`.
- Bad: a glob asks (`ls *.md`), so do braces; `find . -name '*.md'` stays quiet.
- Bad: a link inside the vault that leads out is not seen by a text check, as with the read tool.
- Bad: a read in a pattern starting with `/` (`grep '/api/' .`) asks. Accepted.

## Implementation Plan

- `shared/shell-readonly.json`, `agent/shell_readonly.rs` (tests: the table of reads and the bypass attempts), `bash_rules::split` and `is_assignment` visible to it.
- `features/opencode/rust/transport.rs` (`Ask.via`), `opencode_events.rs` (`call_name`), `modes.rs` (`reads_only`, `codemode_call`, the header), their tests and the per-mode golden.
- Spec: `SPECs/opencode-backend-spec.md` (A1, mode table, 10.9); `SPECs/native-agent-spec.md` (the permission paragraph).

### Verification

- Unit: the classifier table; the policy per mode, asker and role; the transport with a fake server (inner call answered in `auto` only, a read answered in every mode, a write a card, no session rule).
- Real session (maintainer): `auto` with a script that calls a writing Writer tool; `ls`, `git log | head` and `rg` quiet in manual; `rm`, `git push` and `mkdir` a card.

## More Information

- Evidence: spec 4.3 (shell ask shape), 4.7 (codemode inner calls), 10.9 (session rules and the server's password).
- Related: [ADR 2026-11-24 MCP menu](2026-11-24-show-one-mcp-servers-menu-for-every-agent-backend-and-load-the-global-opencode-config-with-its-servers-off.md) (the `writer` server and codemode).

### Decided in auto mode, review (2026-11-30)

- **Globs ask.** Every unquoted `*`, `?` and `[` refuses read-only, the simple fail-closed rule against `cat .*/.*/x` and `ls .?` reaching outside the vault. `ls *.md` asks; `find . -name '*.md'` and `grep -rn x .` stay quiet.
- **Codemode scope stays "every inner action" in `auto`.** The user said auto "fully accepts code mode", so the answer is not narrowed to Writer's own tools: writes by any enabled MCP server routed through codemode run without a card in `auto`. The spec's `auto` row says so, and a test pins a `slack_send_message` through `execute`.

### Decided with the user (2026-12-01)

- **Writer's reads and edits, in every mode but Plan.** The user: "For mcp and code mode, that only matter if the user isn't in auto mode, auto mean we let everything go through, only other mode where approval is needed will it only have writer as auto approved." Narrowed the same day: outside `auto` only Writer's read tools and edit tools (`create`, `property:set`, `task:add`, ...) are answered. A **destructive** tool (`delete`, `move`, `git:restore`, `git:sync`, `git:resolve`, `project:archive`, `project:unarchive`) and an **open-world** one (`run_python_online`) keep their card. `auto` is unchanged (every inner call of `execute`, whatever server); Plan is unchanged (`execute` denied). A call is answered `once`, never a session rule; another server's tool still gets a card.
- **The split is registry metadata.** `CommandSpec::destructive` (set by `destroys` in the `cmd!` macro) joins `open_world`; `ToolSpec::needs_card` is what the policy reads (MCP's `destructiveHint` stays `true` for every write). `CommandSpec::destroys_when` names a flag that makes one call destructive (`overwrite` on `create` and `excalidraw:create`): such a call, or one whose arguments Writer cannot see, is a card. No name list; a registry test pins both sets.
- **Identifying Writer's tool.** The adapter's name for a registry tool (`OpencodeAdapter::tool_name`, also what Plan's allow-list uses). OpenCode names an action only `<server>_<tool>`, so the server name is the only signal: the config reserves `writer` (ours when wired, a disabled placeholder otherwise) and the `writer_` namespace (such a server never starts), so no other server can raise a `writer_<tool>` action. A sub-agent is answered only if its role may write.

### Amended 2026-12-04: Writer's config removes Code Mode

[The 2026-11-23 ADR amendment](2026-11-23-add-opencode-as-an-agent-backend-driven-through-its-v2-server.md) denies the codemode `execute` tool in Writer's config (resource `*`), which removes Code Mode, and sets `codemode: false` on Writer's server entry: the tools of Writer's server and of a user-enabled MCP server are direct `<server>_<tool>` calls. The codemode answers above therefore fire only for an `execute` request that slips past the deny; they stay in `modes.rs` unchanged, and in `auto` such a request would still be answered permissively — the deny, not the policy, is what removes Code Mode. The read-only shell answers are unchanged.

### Amended 2026-12-07: `auto` widened, Code Mode a proper path again

[ADR 2026-12-07](2026-12-07-let-auto-mode-approve-everything-but-real-risk-and-make-code-mode-a-proper-path.md) — decided with the user. In `auto` Writer now answers every request of the chat (or a writing role) itself, direct shell and web included, except the real-risk cards there (destructive/overwrite Writer tools, unconfined edits, unseen shell commands, the question tool; the shell gate still refuses first). The codemode answer above is therefore load-bearing again and no longer "whatever the inner action": a destructive Writer tool or an `asks_when` call keeps its card inside a script too. Code Mode itself is allowed again (`execute` no longer denied; Writer's tools stay direct through `codemode: false`), superseding the 2026-12-04 amendment below in that part. "Writer never writes a session-level allow" stands.

### Amended 2026-12-12: `auto` answers every shell command

[ADR 2026-12-12](2026-12-12-answer-every-shell-command-in-auto-in-the-opencode-backend.md) — decided with the user. The "unseen shell commands" exception of the 2026-12-07 amendment above is gone: in `auto` every shell request is answered `once`, direct or inside a script, seen or not, a process-environment read included. The read-only shell answer above is unchanged in the other modes, and the shell gate still refuses what it refuses first.

### Amended 2026-12-23: the read-only list is an allow-list of flags (decided in auto mode, review)

The list named each program's writing or running arguments, so a flag nobody had thought of was allowed: `sort --files0-from=list`, `md5sum -c list` and `strings @list` read every file named in the list, anywhere on disk. The same held for `file -f`, `find -files0-from`, `wc` and `du --files0-from`, `printf -v PATH` (which changes the programs the rest of the line runs), and for the words the check read badly (`tail -5f`, `grep -rf/etc/hosts`). This replaces the "listed program with an unknown writing flag" consequence above.

- `shared/shell-readonly.json` lists, per program and per git subcommand, the only flags it may be given. A flag not listed asks. Long flags match exactly, so an abbreviation asks. There are no deny lists. Programs that only print their words (`echo`, `true`, `false`) take any flag.
- A one-dash word is a listed whole word (`find -name`) or a cluster of listed letters, where a `valued` letter takes the rest of the cluster. A letter is `valued` only when it takes a value on both the BSD and the GNU program.
- The next word is read as a flag's value (not judged as a flag, not counted as an operand) only for the flags of `takesNext`, and only when the word before the flag could not have taken the flag itself (`find -name -perm -delete` judges `-delete`).
- After `--` a word is judged as a flag, except where the rule says `endOfOptions` (grep, `rg`, `printf`). For `maxOperands` rules (`uniq`, `xxd`) every word after the first operand is an operand, dash or not: BSD programs read it as the output file. A `--` that may be the value of the flag before it ends nothing.
- A word starting with `@` asks only for a program that reads response files (`responseFiles`: `strings`; the macOS manual pages of the other listed programs name none).
- A word holding a text of `askIfContains` asks: `%G` (git's signature placeholders start the configured `gpg.program`), `signature` in `for-each-ref`, `branch` and `tag`, and `:/`, `:..`, `:(` (any long-form pathspec magic), `:!/`, `:^/` in any git word (a pathspec or `rev:path` that starts above the folder).
- (Superseded by the note on links below.) Flags that follow links are left out (`find -L`, `find -H`, `find -follow`, `find -xtype`, `rg -L`, `du -L`, `du -H`, `ls -L`, `ls -H`, `stat -L`, `tree -l`, `diff -r` (it follows the links it meets), `git cat-file --follow-symlinks`, with their long forms); `grep -R` and `file -L` stay.
- A safe flag missing from the list costs a card; adding it is one word of JSON.
- The scanner reads words as a POSIX shell does: a backslash-newline is deleted (also inside double quotes), only space, tab and newline separate words, words after the target of `&>` refuse the line (dash and ksh read `&` then `>`), and so does a here-document delimiter that only bash and zsh would see across two lines.

Residuals, accepted (review):

- A `pretty.<name>` alias of the user's git config can hold `%G`, and `log.showSignature` shows signatures with no flag.
- In a vault inside a larger repository, git history reads are repository-wide: `git log -p` and `git show HEAD` print files above the vault, and `rev:path` without `./` (`git show HEAD:other/a.md`) is relative to the repository root, which no rule on the word can tell from a path below.

### Amended 2026-12-23, final review of the branch (decided in auto mode, review)

- A bare number touching `>` or `<` is a descriptor only when it is one ASCII digit with no line continuation in or after it. On any other bare number the shells disagree, so the line asks: bash reads `12>` as a descriptor where zsh, dash and ksh read an argument (`rg -e 12>/dev/null -- --pre=sh n.md` runs the note as a script in bash), and zsh reads `2\<newline>>` as an argument where the others read a descriptor. A quoted or escaped number is an argument in every shell.
- 2026-12-23: a line continuation between `&` and `>` asks: bash and `/bin/sh` delete it and read `&>`, one command that gets the words after the target, where zsh, dash and ksh run `&` and then `>` (`find . &\<newline>>/dev/null echo -delete` deletes in bash). Between any other two operator characters the shells that accept the line read it as the scanner does, or the second character already asks.
- 2026-12-23: the operator that joins two commands is taken by the scanner (`Segment::next`), which the shell gate and its literal variables read, and no code reads the text between commands: there a continuation, a comment or a here-document's body hid the pipe, so a skill's script piped into `python3 -` ran instead of being denied.
- `printf` is a builtin that evaluates a numeric argument (zsh and ksh run a substitution inside an array index) and assigns a variable (`%n`). Its format holds only `%[-0-9.]*[sbcq%]` and the escapes of `formatEscapes`: zsh reads `\u0025` as the `%` of a conversion, and `%\x6e` as `%n` (ksh too).
- `git show-ref`, `git reflog -n 5` and `git reflog HEAD` are read-only.
- In the shell gate, a `cd` leaves the rest of a rewritten line unasked only when its words surely name a folder in the vault: one plain target held to the read-only list's path rule (no `..` anywhere, no `~`, an absolute path only below the root), as the last word, after no option but `-L` and `--`. `-P` follows a link and then takes the parent of where it leads (`cd -P link/..`), and zsh reads two words (`cd -old new`, `cd notes -L`) as a replacement in the current folder's path. Before, `cd /etc && cat hosts && python3 -c 1` ran the `cat` unasked. Residual: a `CDPATH` exported by the user's own shell profile can send `cd d` elsewhere (setting it in the line already asks).

### Amended 2026-12-23: the check confines names, not link targets (decided in auto mode, review)

The check confines the names in the command, not what they resolve to. A link inside the vault that leads out can be read by any listed program. Making links a boundary needs a check on disk (`fs_entry.rs`), not flags. `cat link/f`, `diff dA dB` and `rg x link` read through such a link with no card, and `find . -type l` lists them, so a link flag reaches nothing an operand cannot already name.

This supersedes the sentence of the first 2026-12-23 note that left every link-following flag out:

- Listed again: `ls -L` and `-H` (with their long forms), `stat -L`, `du -H`, `find -H`, `find -xtype`, `diff -r`, `git cat-file --follow-symlinks`. `grep -R`, `file -L`, `readlink -f`, `realpath` and the `find` tests stay.
- Still left out, because a link to a large folder makes the walk unbounded: `find -L` (and `-follow`), `du -L`, `rg -L`/`--follow`, `tree -l`. This bounds those four only: `ls -RL`, `diff -r` and `grep -R` walk through links too.
