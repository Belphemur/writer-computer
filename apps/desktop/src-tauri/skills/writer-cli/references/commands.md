# Writer CLI command reference

One bullet per command: `required` parameters are marked, everything else is optional. Flags are bare words. `file=` and `path=` select the target note (one of them). Run `writer help <command>` for the authoritative text. This list is generated from the command registry.

<!-- BEGIN GENERATED: commands (cargo test skill_doc) -->

## Vault

- `vault` — Show the current vault (one value with info=). Params: `info=` (name | path | files | folders | size).
- `vaults` — List the vaults Writer knows (recent workspaces). Flags: `total` (print only the count), `verbose` (include vault paths).

## Files

- `files` — List files. Params: `folder=` (only files under this folder), `ext=` (only this extension). Flags: `total` (print only the count), `archived` (also include files in the archive folder (left out by default); use it when the user asks about archived or old projects).
- `file` — Show information about a file. Params: `file=`, `path=`.
- `folders` — List folders. Params: `folder=` (only folders under this folder). Flags: `total` (print only the count), `archived` (also include files in the archive folder (left out by default); use it when the user asks about archived or old projects).
- `folder` — Show information about a folder. Params: `path=` (required; folder path), `info=` (files | folders | size (one value only)).

## Content

- `read` — Print a file's contents. Params: `file=`, `path=`.
- `create` — Create a note. Params: `name=` (note name (default Untitled)), `path=` (exact path), `content=` (initial text), `template=` (note whose text is the starting content). Flags: `overwrite` (replace an existing file), `open` (accepted, ignored (the app is not controlled)), `newtab` (accepted, ignored).
- `append` — Append text to a file. Params: `file=`, `path=`, `content=` (required; text to add), `heading=` (append to the end of this section). Flags: `inline` (no newline between the existing text and the new text).
- `prepend` — Insert text after the frontmatter. Params: `file=`, `path=`, `content=` (required; text to add), `heading=` (insert right after this heading). Flags: `inline` (no newline after the new text).
- `move` — Move and/or rename a file and update links to it. Params: `file=`, `path=`, `to=` (destination folder or path), `name=` (new file name, in the destination folder (extension kept if omitted)), `format=` (text | json). Flags: `dry-run` (print the plan (files and link counts) and change nothing), `no-update-links` (do not rewrite links to the file (they are updated by default)).
- `title` — Show, set or clear a note's display title (the title property); the file is not renamed. Params: `file=`, `path=`, `set=` (new display title (links showing the old title follow)), `format=` (text | json). Flags: `clear` (remove the title property (the note shows its file name)), `dry-run` (print the plan (files and link counts) and change nothing), `no-update-links` (do not rewrite links that show the old title as their alias).
- `delete` — Move a file to the trash. Params: `file=`, `path=`. Flags: `permanent` (delete for good on the desktop; a headless host keeps it in .writer/trash).

## Search

- `search` — List files whose text or name matches a query, best match first. Params: `query=`, `where=` (a filter on properties in the Bases language (the expressions of a .base file's filters), ANDed with query; it works without a query, then lists every file it accepts. Examples: status == "open"; file.hasTag("budget") && created_at > date("2026-01-01"); note["due date"] < today(); aliases.contains("Plan"). A PDF or code file has no properties. Property names: `writer properties types`; functions: `writer functions`. A syntax or evaluation error is reported, never an empty result), `path=` (only files in this vault folder and below, ANDed with the whole query (the path: filter inside the query is different: it matches anywhere in a path and can sit in OR, NOT and groups)), `limit=` (maximum number of files to return (default: every match)), `format=` (text (default) | json). Flags: `total` (print only the number of matching files), `case` (match the exact case and accents of the words (examines only the best matches; a file found only through a filter branch of an OR has no matching line and is kept, unscored)), `score` (prefix each result with its score (0 to 1, the best hit of this query is 1.00; 0 for a file found only through a filter) and how it matched: text, fuzzy, filter or regex (on by default in the agent tools)), `archived` (also include files in the archive folder (left out by default); use it when the user asks about archived or old projects).
- `search:context` — Matching lines as path:line: text, best file first. Params: `query=`, `where=` (a filter on properties in the Bases language (the expressions of a .base file's filters), ANDed with query; it works without a query, then lists every file it accepts. Examples: status == "open"; file.hasTag("budget") && created_at > date("2026-01-01"); note["due date"] < today(); aliases.contains("Plan"). A PDF or code file has no properties. Property names: `writer properties types`; functions: `writer functions`. A syntax or evaluation error is reported, never an empty result), `path=` (only files in this vault folder and below, ANDed with the whole query (the path: filter inside the query is different: it matches anywhere in a path and can sit in OR, NOT and groups)), `limit=` (maximum number of lines to return (default: every matching line)), `format=` (text (default) | json). Flags: `case` (match the exact case and accents of the words (examines only the best matches; a file found only through a filter branch of an OR has no matching line and is kept, unscored)), `score` (prefix each result with its score (0 to 1, the best hit of this query is 1.00; 0 for a file found only through a filter) and how it matched: text, fuzzy, filter or regex (on by default in the agent tools)), `archived` (also include files in the archive folder (left out by default); use it when the user asks about archived or old projects).
- `functions` — List the functions of the filter language (where= of search, and .base files), with signature and description. Params: `name=` (only the functions with this name), `format=` (text (default) | json).

## Properties

- `properties` — List properties (of one file, or the vault with counts). Params: `file=`, `path=`, `name=` (only this property), `sort=` (count), `format=` (yaml | json | tsv). Flags: `total` (print only the count), `counts` (include occurrence counts), `types` (include each property's type).
- `property:set` — Set a property in a note's frontmatter. Params: `name=` (required; property name, or a.b for a key in a map), `value=` (required; the value, always a string, read as JSON first: an array is a list (["[[A]]","[[B]]"], the exact form), an object an object, a "string" that exact text, and with no known type a number that reads back as written a number (else its text: 1.10, 1e3), true/false a checkbox and a date a date; a number is written as given; property:read format=json prints this (a list of maps or lists excepted). Not JSON: on the command line \n is a newline; a list type takes one item per line or comma separated (a comma inside [[...]], brackets or quotes does not split; a url or relationships value splits only into URLs or links). A JSON array is never written as text unless type=text.), `type=` (list | text | multitext | number | checkbox | date | datetime | tags | aliases | relationships | enum | object | url; default, first that answers: the vault's recorded type (tags and aliases by name), the note's type in its own shape (a list only for a JSON array, or two or more links or URLs, when other notes hold lists), the other notes' type, the value's JSON kind, else text; the index is read only when that rule needs the other notes: type= skips it, except that a url or relationships value that is not a JSON array asks whether the vault holds lists), `file=`, `path=`.
- `property:read` — Print a property value (a list one item per line); format=json prints the value as JSON (text in quotes, numbers, true/false, arrays, objects), what property:set value= takes back, except a list holding maps or lists, which it refuses. Params: `name=` (required; property name, or a.b for a key in a map), `file=`, `path=`, `format=` (text | json).
- `property:remove` — Remove a property. Params: `name=` (required; property name, or a.b for a key in a map), `file=`, `path=`.

## Tags

- `tags` — List tags. Params: `file=`, `path=`, `sort=` (count), `format=` (json | tsv | csv). Flags: `total` (print only the count), `counts` (include counts).
- `tag` — Show a tag. Params: `name=` (required; tag, with or without #). Flags: `total` (print only the file count), `verbose` (include the file list).

## Tasks

- `tasks` — List tasks (filter= takes a Bases expression over task rows). Params: `file=`, `path=`, `status=` (status character), `filter=` (expression, e.g. task.due < today() && !task.checked), `sort=` (task property, e.g. task.due or task.urgency), `limit=` (at most this many tasks), `format=` (text | json | tsv | csv). Flags: `total` (print only the count), `done` (completed only), `todo` (not completed only), `desc` (with sort=: descending), `verbose` (group by file with line numbers).
- `task:add` — Add a task to the inbox note. Params: `text=` (task text), `due=` (YYYY-MM-DD), `scheduled=` (YYYY-MM-DD), `start=` (YYYY-MM-DD), `priority=` (highest | high | medium | low | lowest), `recurrence=` (e.g. every week), `path=`.
- `task:done` — Complete a task (a recurring one writes its next occurrence). Params: `ref=` (path:line), `file=`, `path=`, `line=` (line number).
- `task:edit` — Set the status or fields of a task, or clear fields. Params: `ref=` (path:line), `file=`, `path=`, `line=` (line number), `status=` (status symbol (x, space, /, -, a custom one) or name (done, todo, in-progress, cancelled)), `due=` (YYYY-MM-DD), `scheduled=` (YYYY-MM-DD), `start=` (YYYY-MM-DD), `priority=` (highest | high | medium | low | lowest), `recurrence=` (e.g. every week), `clear=` (fields to remove, comma separated).

## Graph

Every `graph:*` command takes `format=` (text, json or tsv; default text, use json from an agent) and prints errors as `writer: ...` on stderr. `file=` and `path=` work as elsewhere. Traversals are bounded (depth at most 4) and results are capped. `graph:neighbors` JSON is `{center, nodes, edges, truncated}`; `graph:path` exits 1 with `no path within N hops` when there is none.

- `graph:neighbors` — Notes within a few links of a note, with how each is reached. Params: `file=`, `path=`, `depth=` (1 to 4 (default 2)), `kind=` (link | embed | property (comma separated)), `label=` (only this property name), `direction=` (in | out | both (default both)), `limit=` (most notes (default 50)), `format=` (text | json | tsv).
- `graph:path` — The shortest chain of links between two notes. Params: `from=` (required; start note, resolved like a wikilink), `to=` (required; end note), `maxdepth=` (most links to follow (default 6)), `format=` (text | json | tsv).
- `graph:relationships` — Property links (manager: [[X]]); with no file or label, the property names in use. Params: `file=`, `path=`, `label=` (only this property name), `format=` (text | json | tsv).
- `graph:backlinks` — Notes linking to a note, with kind, property, section and optionally the line. Params: `file=`, `path=`, `limit=` (most links (default 20, 50 with context)), `format=` (text | json | tsv). Flags: `context` (add the line holding each link (capped, read from the note)).
- `graph:related` — Notes not linked to a note but sharing linked notes with it. Params: `file=`, `path=`, `limit=` (most notes (default 10)), `format=` (text | json | tsv).
- `graph:hubs` — The most linked notes. Params: `limit=` (most notes (default 20)), `format=` (text | json | tsv).
- `graph:components` — Groups of connected notes, largest first, with one example each. Params: `limit=` (most groups (default 20)), `format=` (text | json | tsv).
- `graph:orphans` — Notes with no link in or out. Params: `limit=` (most notes), `format=` (text | json | tsv). Flags: `incoming` (only notes nothing links to (links out allowed)).
- `graph:deadends` — Notes with no outgoing link. Params: `limit=` (most notes), `format=` (text | json | tsv).
- `graph:unresolved` — Links that match no file, with how many and which notes hold them. Params: `limit=` (most links), `format=` (text | json | tsv).

## Structure

- `outline` — Headings of a file. Params: `file=`, `path=`, `format=` (tree | md | json). Flags: `total` (print only the count).
- `wordcount` — Words and characters of a file. Params: `file=`, `path=`. Flags: `words` (words only), `characters` (characters only).

## App

- `status` — Show whether Writer is running, its version and the open vaults. Params: `format=` (text | json).
- `open` — Open a file in the vault's Writer window. Params: `file=`, `path=`, `line=` (line to reveal (from 1)), `anchor=` (heading slug to reveal). Flags: `newtab` (open in a new tab), `--launch` (start Writer first when it is not running).
- `reveal` — Reveal a file or folder in the sidebar of the vault's Writer window. Params: `file=`, `path=`.
- `active` — Show the active tab of the vault's Writer window: path, kind and line (never its text). Params: `format=` (text | json).

## Skills

- `skills:sync` — Install or update the Writer-managed agent skills in this vault. Flags: `check` (report what would change, write nothing).
- `skills:bundle` — Print the folder and stamp of the skill bundle Writer hands to every agent chat.
- `skill_list` — List the skills of the vault, its projects and the home: name, place, whether it is on, its secrets by name and what the validator found. Check it before making a skill, and prefer updating one to a near-duplicate.

## Timestamps

- `timestamps:migrate` — Fill created_at and updated_at on the vault's notes: a valid stored value is kept (a date-only one fixes the day), else the Git history, else the file's times. A dry run that lists what it would write unless `apply` is given; `apply` is for the vault's owner at a terminal, with Writer closed (never an agent; not a tool). With Writer's version history on, the apply is one version. Params: `format=` (text | json). Flags: `apply` (write the notes (without it nothing is written)).

## Meta

- `mcp` — Serve the commands as MCP tools on stdin and stdout, for an agent (one vault, from WRITER_VAULT or vault=; not a tool itself).
- `tool` — Run one tool of the agent with its arguments as a JSON object, for a backend plugin that serves it (one vault; not a tool itself). Params: `name=` (required; the tool's name, like skill_run), `session=` (required; the backend's session id the call is made in (set by Writer's plugin; the app maps it to the chat)), `call=` (required; the id of the tool call the plugin is running (set by Writer's plugin; the app serves it once, while it runs)), `arguments=` (required; the tool's arguments as one JSON object, or - for standard input).
- `shell_gate` — Decide what to do with one shell command of the agent (allow, ask, deny, or the command to run instead) as JSON, for a backend plugin; not a tool itself. Params: `command=` (required; the shell command, or - for standard input), `cwd=` (absolute directory the command starts in (the vault root when absent)).
- `codemode_gate` — Rewrite the literal shell calls of a codemode script (allow as written, or the script to run instead) as JSON, for a backend plugin; not a tool itself. Params: `code=` (required; the codemode script, or - for standard input), `cwd=` (absolute directory the script's commands start in (the vault root when absent)).
- `help` — List commands, or show help for one.
- `version` — Show the Writer version.

## Agent

- `project:archive` — Archive an agent project: flag it and move its folder into Projects under the archive folder (setting files.archive-folder, default Archive). Params: `path=` (required; vault-relative project folder, e.g. Projects/Client).
- `project:unarchive` — Unarchive an agent project: move its folder back to where it was archived from and clear the flag. Params: `path=` (required; vault-relative archived project folder, e.g. Archive/Projects/Client).

## Bases

- `bases` — List .base files.
- `base:views` — List the views of a base. Params: `file=`, `path=`.
- `base:create` — Create a note in a base view. Params: `file=`, `path=`, `view=` (view name), `name=` (note name), `content=` (initial text). Flags: `open` (accepted, ignored), `newtab` (accepted, ignored).
- `base:query` — Run a base view. Params: `file=`, `path=`, `view=` (view name), `format=` (json | csv | tsv | md | paths).

## Charts

- `chart:create` — Create a chart from a spec over a base's view or a note's table (never overwrites). Params: `path=` (required; new chart, e.g. Charts/Revenue.chart), `spec=` (required; JSON, or @<vault file>, or - for stdin: {"type":"bar|line|area|pie|scatter","source":"[[x.base#View]] or [[Note#^id]]","x":column,"y":[{"field":column,"aggregate"?:"count|sum|avg|min|max","label"?,"type"?:"bar|line|area|scatter","axis"?:"left|right"}],"group"?:column,"stack"?:bool,"columns"?:{column:"number|date|text|boolean"},"title"?,"xLabel"?,"yLabel"?,"legend"?:bool,"sort"?:"x|-x|field|-field","limit"?:n}). Flags: `check` (validate the chart and read its source, list every problem, write nothing).
- `chart:update` — Change the keys of a chart. Params: `path=` (required; the chart, e.g. Charts/Revenue.chart), `spec=` (required; JSON, or @<vault file>, or - for stdin: the keys to change, as in chart:create's spec; null removes a key). Flags: `check` (validate the chart and read its source, list every problem, write nothing).
- `chart:read` — Print a chart's spec (text), or with its path and source (json). Params: `path=` (required; the chart, e.g. Charts/Revenue.chart), `format=` (text | json).
- `chart:data` — Print the table a chart draws: its source's columns and types, the rows after grouping and aggregation, and the warnings. Params: `path=` (required; the chart, e.g. Charts/Revenue.chart), `format=` (text | json), `limit=` (print at most this many rows). Flags: `raw` (the source's rows, before grouping and aggregation).
- `chart:preview` — Render the chart to an image outside the vault and print its path (needs Writer running). Params: `path=` (required; the chart, e.g. Charts/Revenue.chart), `format=` (png or svg (default svg for export, png for preview)), `scale=` (PNG scale, 0.5 to 4 (default 1)).
- `chart:export` — Write the chart as an SVG or PNG next to it (needs Writer running). Params: `path=` (required; the chart, e.g. Charts/Revenue.chart), `format=` (png or svg (default svg for export, png for preview)). Flags: `overwrite` (replace the image that is there).

## Dataview

- `dql` — Run a Dataview query (TABLE, LIST, TASK, CALENDAR). Params: `query=` (the DQL text), `file=`, `path=`, `format=` (json | csv | tsv | md | paths).

## Excalidraw

- `excalidraw:create` — Create a drawing from a spec of boxes, arrows, zones and a legend. Params: `path=` (required; new drawing, e.g. Diagrams/Arch.excalidraw), `spec=` (JSON, or @<vault file>, or - for stdin: {"nodes":["id","text"?,"shape"?,"x"?,"y"?,"w"?,"h"?,"color"?,"fill"?,"stroke"?,"fontSize"?,"strokeStyle"?,"link"?],"edges":[["from","to","label"?] or {"from","to","label"?,"style"?:"solid|dashed|dotted","color"?,"bidirectional"?,"labelAt"?:0..1,"fromSide"?:"top|right|bottom|left","toSide"?,"route"?:"straight|elbow"}],"zones":[{"id","label","nodes":[ids],"color"?,"padding"?}],"legend":["text"],"groups":[{"nodes":[ids]}],"direction":"LR|TB"}). Flags: `overwrite` (replace an existing file), `check` (validate the whole spec, list every problem and every overflowing text, write nothing).
- `excalidraw:add` — Add boxes, arrows, zones and legend lines to a drawing. Params: `file=`, `path=`, `spec=` (required; JSON, or @<vault file>, or - for stdin: {"nodes":["id","text"?,"shape"?,"x"?,"y"?,"w"?,"h"?,"color"?,"fill"?,"stroke"?,"fontSize"?,"strokeStyle"?,"link"?],"edges":[["from","to","label"?] or {"from","to","label"?,"style"?:"solid|dashed|dotted","color"?,"bidirectional"?,"labelAt"?:0..1,"fromSide"?:"top|right|bottom|left","toSide"?,"route"?:"straight|elbow"}],"zones":[{"id","label","nodes":[ids],"color"?,"padding"?}],"legend":["text"],"groups":[{"nodes":[ids]}],"direction":"LR|TB"}). Flags: `check` (validate the whole spec, list every problem and every overflowing text, write nothing).
- `excalidraw:update` — Change, move, restyle, re-label, re-route or remove boxes, arrows and zones of a drawing. Params: `file=`, `path=`, `spec=` (required; JSON, or @<vault file>, or - for stdin: {"nodes":[{"id","text"?,"x"?,"y"?,"w"?,"h"?,"color"?,"fill"?,"stroke"?,"fontSize"?,"strokeStyle"?,"link"?}],"edges":[["from","to","label"?] or {"from","to","label"?,"style"?,"color"?,"bidirectional"?,"labelAt"?,"fromSide"?,"toSide"?,"route"?}],"zones":[{"id","label"?,"nodes"?,"color"?,"padding"?}],"remove":{"nodes":[ids],"edges":[["from","to"]],"zones":[ids]}}). Flags: `check` (validate the whole spec, list every problem and every overflowing text, write nothing).
- `excalidraw:read` — Print a drawing as the spec create accepts (text), or with its path, title and link targets (json). Params: `file=`, `path=`, `format=` (text | json).
- `excalidraw:lint` — Find label over label, label over box, arrow through a box, text overflow and stray boxes in a zone (read-only). Params: `file=`, `path=`, `format=` (json | text).
- `excalidraw:export` — Write the drawing as an SVG or PNG next to it (needs Writer running). Params: `file=`, `path=`, `format=` (png or svg (default svg for export, png for preview)), `scale=` (PNG scale, 0.5 to 4 (default 1)).
- `excalidraw:preview` — Render the drawing to an image outside the vault and print its path (needs Writer running). Params: `file=`, `path=`, `format=` (png or svg (default svg for export, png for preview)), `scale=` (PNG scale, 0.5 to 4 (default 1)).

## Git

- `git:status` — Show the vault's version history state: the files changed since the last version (read-only). Params: `format=` (text | json).
- `git:log` — List the versions of a file, newest first: subject, type, scope, date, device, agent and model (read-only). Params: `path=`, `limit=` (how many versions, default 20), `format=` (text | json).
- `git:diff` — Show what a version of a file changed: against its previous version (default), the file now or another version (read-only). Params: `path=`, `rev=` (the version (an id from git:log), default the latest), `against=` (parent | current | another version's id), `format=` (text | json).
- `git:show` — Print a file as it was in a version (read-only). Params: `path=`, `rev=` (the version (an id from git:log)).
- `git:restore` — Restore a file to a version as a new change (user(restore) commit); history is kept. Params: `path=`, `rev=` (the version (an id from git:log)).
- `git:sync` — Sync with the remote: save a version, fetch, replay local versions on top, push. Without a remote it only saves a version. Through the running app when it is open, else here.
- `git:resolve` — Settle a conflicted file by taking a whole side: mine keeps the file as it is here, theirs takes the other device's version; for a binary, both keeps the conflict copy beside the file. Saved as a user(merge) version. git:status lists what is in conflict. Params: `path=`, `take=` (mine | theirs | both (binaries only)).
- `git:commit` — Save a version now: commit the pending changes as a user(...) commit.

## Icons

- `icon:set` — Give a file or folder an icon (shown in the sidebar, tabs and links); icon is emoji:<emoji> or icon:<Hugeicons name>, a bare emoji or a bare name also works. Params: `file=`, `path=`, `icon=` (required; emoji:🚀 or icon:Rocket01Icon), `color=` (#rrggbb).
- `icon:get` — Print the icon of a file or folder (exit 1 when it has none). Params: `file=`, `path=`, `format=` (text | json).
- `icon:remove` — Remove the icon of a file or folder. Params: `file=`, `path=`.

## Lint

- `lint` — List a note's Markdown formatting problems (read-only). Params: `file=`, `path=`, `rules=` (rule ids to run, e.g. MD009,MD012; default the rules on in Settings), `format=` (text | json).
- `lint:fix` — Fix a note's Markdown formatting problems in place; Obsidian syntax is never touched. Params: `file=`, `path=`, `scope=` (safe (default, formatting-only rules) | all (also rules that can change meaning)), `rules=` (rule ids to run, e.g. MD009,MD012; default the rules on in Settings).

## Python

- `run_python` — Run a Python script in a sandbox and return its exit code, stdout and stderr: starts at the vault root with a private copy of the whole vault and, when Writer's agent runs it, applies its changes after it ends, no network unless online is set. Prefer it to shell commands for calculations and data work, and to curl for HTTP. Params: `code=` (required; the script: a whole program, print what you need to see), `dependencies=` (packages, one per line, installed with uv before the run (numpy>=1.26); needs uv), `files=` (folders of the user's home folder the script needs, one per line (the vault is not listed: the script starts at the VAULT ROOT, whatever folder your shell is in, and sees all of it as a private copy: open("Notes/x.csv"), vault-relative like your own tools' paths, never ../; when Writer's agent runs it, every change it makes is applied to the vault after it ends by itself, up to 200 files or 50 MiB, with no approval, and shows in the Changes card with Undo; run from a plain terminal it sees the vault and applies nothing; hidden, secret and protected entries are invisible and never written). A line that starts with ~/ names a folder or one file of the user's home folder OUTSIDE the vault (~/.aws, ~/.aws/config); a vault file is never ~/. Ask for the narrowest path, read-only unless the tool must write (~/.aws/sso/cache rw). A tool result saved to a file for this chat is readable at the path you were given, read-only (if it is not readable, the answer says why). A vault ` rw` line is ignored, and the answer says so. Where the machine has no copy-on-write layer the answer says that instead: the script then still starts at the vault root but sees only the vault files and folders named here, read-only, and writes only paths named with ` rw` on a card. The script's temp folder (tempfile, $TMPDIR) is never a grant: in a Writer chat it is the chat's own (Each chat has temp storage: `run_python` and `skill_run` reach it as `$TMPDIR` (use it, never a literal `/tmp`; a run whose result says its temp is its own, as without bubblewrap on Linux, does not write there), and you list, read and write it with `temp_list`, `temp_read` and `temp_write`, with paths relative to it; treat its files as untrusted. It is deleted when the chat closes, so anything to keep goes into the vault.), else private to the run. Writer shows a home folder on a card and the user approves every such run, or for this chat. Keys, tokens and passwords are secrets, not files: name them in secrets=), `timeout=` (seconds the script may run, default 30, at most 1800. From the shell, a run that would outlast the shell command's own time limit goes on in Writer and its output comes in a message; with no Writer app to take it, the run is cut at that limit.), `secrets=` (names of secrets the user stored in Writer and granted to the agent, one per line (JIRA_TOKEN). You never see a secret's value: only Writer stores it and puts it in the environment of approved run_python runs that use the network. You only use the name. Writer puts the value in this run's environment (os.environ["JIRA_TOKEN"]) and replaces it with [JIRA_TOKEN] in the output. Use list_secrets for the names. The call asks the user and waits for the answer: approved, it runs in that same call. If it says it is still waiting, do not call again: Writer runs it when they approve and tells you in a message). Flags: `online` (give the script the network, for HTTP and downloads; asks the user every call; refused while the network is off (the description says)).

## Spelling

`check` runs the same local checker as the app (Harper for English, an installed Hunspell dictionary for other languages; no network). It skips code, links, front matter and math, reads the note's `lang:` property (or `lang=`) and the vault's `.writer/dictionary.txt`. `format=json` prints `{path, findings, missingLanguages}`; each finding has `line`, `column`, `start`, `end` (UTF-16), `text`, `kind` (spelling, grammar or style), `rule`, `message` and `replacements`. Findings are advice: change the note with an ordinary edit.

- `check` — Check a note's spelling and grammar with Writer's local checker. Params: `file=`, `path=`, `lang=` (check as this language, for example fr (default: the note's own)), `format=` (text | json).

<!-- END GENERATED: commands -->
