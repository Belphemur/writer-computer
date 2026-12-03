---
name: writer-skills
description: Make, update and test a skill for this vault or a project with skill_list, skill_create, skill_update and skill_run. Use when work is complex, has several steps or repeats, when the user asks for a skill, or before ending such a task.
---

# Writing a skill

A skill is a folder `.agents/skills/<name>/` in the vault or in a project, following the Agent Skills spec (agentskills.io/specification). Every chat that has the skill switched on sees its name and description, and reads the rest when it uses it. Make one when a task is complex, has several steps, or the user asked for it before. A skill also keeps what you learned (the commands, the edge cases, the user's choices).

## Tools

- `skill_list`: every skill, its place, whether it is on, its secrets by name and what the validator found. Check it first, and update a skill rather than make a near-duplicate.
- `skill_create`: `name`, `description`, `body`, `place` (`vault`, the default, or a project's folder), `files` (a JSON object: a path under `scripts/`, `references/` or `assets/` to its whole text) and `secrets` (names only).
- `skill_update`: the same, for a skill that exists; what you leave out stays, and front matter you do not name (`allowed-tools`, `license`) is kept as it is.
- `skill_run`: `skill` (its name), `script` (a path under `scripts/`, like `scripts/run.py`), `args` (a list of strings) and `place` when two skills share a name. Python only.

Create and update validate first and write nothing on a finding: read it and fix the call. Then the call asks: the user sees the files in a card, with the secrets, and the call waits for their answer (about 100 seconds). If they approve, it is written in that same call and you get the result; if they deny, the call says so. If it comes back saying it is waiting for the user to review, stop: Writer tells you the answer in a message, then call again with the same arguments. A changed argument is a new review. Never work around a refused or unanswered review. You cannot delete a skill or switch one off; the user does that in Settings > Agent > Skills. A change applies to the next chat, not the one running.

A call is at most 64 KiB in all (every file's text together, JSON-encoded). A skill may hold up to 40 files, 256 KB each and 1 MB together, so a large skill grows over several calls: `skill_create` with `SKILL.md` and the first files, then a `skill_update` per few files (files you leave out stay). Each call is its own review.

## The format

- `name`: 1 to 64 characters, lowercase letters, digits and single hyphens, no leading or trailing hyphen; it is the folder name.
- `description`: 1 to 1024 characters. Say what it does and when to use it, with the words a user would say. Agents pick skills by this line.
- `body`: Markdown, short (under 500 lines). Steps, when to ask the user, what to check. Keep detail in `references/`.
- Optional folders: `scripts/` for code, `references/` for documents read on demand, `assets/` for templates and data. Refer to files by relative path from the skill's folder.

## Put the work in a script

A skill whose work is a script gives the same result every time. The instructions say when to run it and how, and what to show the user.

1. Write the script in `scripts/` (Python: `scripts/run.py`). It takes arguments, prints what it did, and has `--dry-run` where it changes anything: the dry run prints the plan and changes nothing.
2. Test it with `run_python` before you create the skill, on a real input. Add `online=true` only when it needs the network; the user approves each such call. See `writer-python` for the sandbox, its limits and the files a script may read.
3. Once the skill exists, run its script only with `skill_run`. A shell command that runs a file from a skill folder is refused: use `skill_run`. A skill without secrets runs with no card while its files are what the user approved; after you change it with a file tool the next run asks once ("changed since you approved it"). A skill with secrets shows a card that names them, and the user can tick "Always allow" for it until it changes. A skill whose scripts need the network says so in its front matter (`metadata: writer-network: online`).
4. In the body: run it with `--dry-run`, show the plan, then run it for real after the user agrees.

A skill with instructions only works, but Settings hints that a script would make it repeatable.

## Secrets

A script that needs a key or token declares it by name in `secrets` (`JIRA_TOKEN`: capitals, digits and underscores). Never put a value in a file, a script, the body or a message, and never ask the user to paste one in the chat. If you need secrets stored before the skill can run, ask for all of them in one `ask_user_for_secret` call (`secrets`, a JSON list of at most 5 with a `name` and `reason` each): one card, a row each. The user types the value in the card, confirms it in a Writer dialog, and Writer keeps it in the system keychain, granted to the agent and nothing else. You never see it: a result names secrets only. `skill_run` hands a run the skill's own declared secrets, never names you give, and the answer has them scrubbed (a value in the output reads as `[JIRA_TOKEN]`). A skill that needs the network or a secret runs only while Python online runs are on in Settings (Agent).

## Ask when unsure

When the target (which sprint, which folder, which account) or a choice is unclear, ask the user with the question tool before you write, and put the answer in the instructions as a rule, not in the script as a constant.

## After creating one

Tell the user the skill's name and where it lives (the vault or the project folder). It is on for the next chat. If you change a skill the user wrote, say what changed.

## When the tools are missing

If `skill_create`, `skill_update` or `skill_run` are not offered as tools (an organization's policy can keep Writer's MCP server out; Writer says so in the chat), run the same call in the shell Writer started for this chat: `writer skill_run skill=<name> script=<file> args=…`, `writer skill_create …` and `writer skill_update …` with the same `key=value` parameters (`writer help <command>` lists them). The card and the approval are the same. While the tools are offered, use them: the shell command refuses and says so.
