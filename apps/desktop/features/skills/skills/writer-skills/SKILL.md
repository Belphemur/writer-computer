---
name: writer-skills
description: Make, update and test a skill for this vault or a project with skill_list, skill_create, skill_update and skill_run. Use when work is complex, has several steps or repeats, when the user asks for a skill, or before ending such a task.
---

# Writing a skill

A skill is a folder `.agents/skills/<name>/` in the vault or in a project, following the Agent Skills spec (agentskills.io/specification). Every chat that has the skill switched on sees its name and description, and reads the rest when it uses it. Make one when a task is complex, has several steps, or the user asked for it before. A skill also keeps what you learned (the commands, the edge cases, the user's choices).

## Tools

- `skill_list`: every skill, its place, whether it is on, its secrets by name and what the validator found. Check it first, and update a skill rather than make a near-duplicate.
- `skill_create`: `name`, `description`, `body`, `place` (`vault`, the default, or a project's folder), `files` (a JSON object: a path under `scripts/`, `references/` or `assets/` to its whole text) `secrets` (names only), `paths` and `network` (see below).
- `skill_update`: the same, for a skill that exists; what you leave out stays, and front matter you do not name (`allowed-tools`, `license`) is kept as it is.
- `skill_run`: `skill` (its name), `script` (a path under `scripts/`, like `scripts/run.py`), `args` (a list of strings) and `place` when two skills share a name. Python only.

Create and update validate first and write nothing on a finding: read it and fix the call. Then the call asks: the user sees the files in a card, with the secrets, and the call waits for their answer (about 100 seconds). If they approve, it is written in that same call and you get the result; if they deny, the call says so. If it comes back saying it is still waiting for the user to review, stop and do not call again: when they answer, Writer writes the skill and tells you the result in a message. A changed argument is a new review. Never work around a refused or unanswered review. You cannot delete a skill or switch one off; the user does that in Settings > Agent > Skills. A change applies to the next chat, not the one running.

One call carries at most 256 KiB of files (the body and description are bounded by SKILL.md's own 64 KiB cap). A skill may hold up to 40 files, 256 KiB each and 1 MiB together, so a large skill grows over several calls: `skill_create` with `SKILL.md` and the first files, then a `skill_update` per few files (files you leave out stay). Each call is its own review. A script may import sibling files from its own `scripts/` folder (flat, or nested beside the entry): the whole folder runs with it, and the run card shows every `.py` file that runs. On some routes a very large single call may still be refused before it reaches Writer; split into modules then.

## The format

- `name`: 1 to 64 characters, lowercase letters, digits and single hyphens, no leading or trailing hyphen; it is the folder name.
- `description`: 1 to 1024 characters. Say what it does and when to use it, with the words a user would say. Agents pick skills by this line.
- `body`: Markdown, short (under 500 lines). Steps, when to ask the user, what to check. Keep detail in `references/`.
- Optional folders: `scripts/` for code, `references/` for documents read on demand, `assets/` for templates and data. Refer to files by relative path from the skill's folder.

## Put the work in a script

A skill whose work is a script gives the same result every time. The instructions say when to run it and how, and what to show the user.

1. Write the script in `scripts/` (Python: `scripts/run.py`). It takes arguments, prints what it did, and has `--dry-run` where it changes anything: the dry run prints the plan and changes nothing.
2. Test it with `run_python` before you create the skill, on a real input. Add `online=true` only when it needs the network; the user approves each such call. See `writer-python` for the sandbox, its limits and the files a script may read.
3. Once the skill exists, run its script only with `skill_run`. A shell command that runs a file from a skill folder is refused: use `skill_run`. A skill without secrets runs with no card while its files are what the user approved; after you change it with a file tool the next run asks once ("changed since you approved it"). A skill with secrets or home folders shows a card that names them. The user's Approve, confirmed in a Writer dialog, trusts the skill for any arguments and any vault files until `SKILL.md` or a file in `scripts/` changes (a script you edit asks again, once); Allow once runs it this time only, and a declined dialog counts as Allow once. A skill run through the shell route offers Approve (this run only) and, in its dropdown, Allow for this chat and Allow for this project; once the user chose one, later runs of that skill, with the same files, need no card. Don't call a skill again to get it approved: the call that opens the card waits for the answer and runs in the same call. A skill whose scripts need the network asks for it with `network=online` on `skill_create` or `skill_update` (`offline` takes it away; without it an update keeps what the skill has): the card says "Uses the network" and only what the user chooses is written to `writer-network`. Don't add it by editing `SKILL.md`: the skill's next run then asks again ("changed since you approved it") and its card shows "Uses the network".
4. In the body: run it with `--dry-run`, show the plan, then run it for real after the user agrees.

A skill with instructions only works, but Settings hints that a script would make it repeatable.

## Secrets

A script that needs a profile or config the user keeps in their home folder (`~/.aws` for boto3, `~/.config/gcloud`, `~/.kube`, `~/.azure`, or one file such as `~/.aws/config`) asks for it with `paths` on `skill_create` or `skill_update`: one path per line, the narrowest (`~/.aws`, or `~/.aws/config`), read-only unless the tool must write (`~/.aws/sso/cache rw`; `rw` outside Writer's list of caches is the user's to allow). Paths outside the vault are invisible to a script until named. `paths` is a request: the card shows each folder with Read-only or Read and write, and only what the user chooses is written to the skill's `metadata` `writer-files`, so the skill may end up with less than you asked (a write you asked for may come back read-only). You never write `writer-files` yourself, and `skill_update` without `paths` keeps the folders as they are; `paths` replaces them. A folder must exist when you ask. A vault path in `paths` is not needed: a skill's script already sees the whole vault from its root and every change it makes is applied (below); a vault ` rw` line is accepted and ignored, with a hint on the skill. Absolute paths, `/tmp` included, are refused; a script's temp folder is a private folder of the skill (use `tempfile` or `$TMPDIR`, never the literal `/tmp`) for that run only: nothing in it survives, so a skill that keeps state between runs keeps it in a vault file. Credential files (`~/.aws/credentials`, `.env`, `~/.docker/config.json`, `~/.netrc`) are never granted and are hidden inside a granted folder, and so are login tokens (`~/.aws/sso/cache`) unless that path is named itself: keys, tokens and passwords are secrets, not files. Never `~/.ssh`, the keychains, other agents' settings, browser profiles, `~/.config/gh`, shell start files, Writer's own data or the home folder itself: a skill that declares one is invalid. The card says the script reads every file in a granted folder, and the user's Approve of the card, confirmed in a Writer dialog, trusts the skill until its files change. A granted `~/.aws` sets `AWS_CONFIG_FILE` and `AWS_SHARED_CREDENTIALS_FILE` (`~/.config/gcloud` `CLOUDSDK_CONFIG`, `~/.kube` `KUBECONFIG`, `~/.azure` `AZURE_CONFIG_DIR`) so the tool finds them though the script's `HOME` is its own. A helper that needs the keychain (`aws-vault` in keychain mode) does not work in the sandbox, and an expired SSO token needs `aws sso login` on the user's machine.

A script that needs a key or token declares it by name in `secrets` (the skill's `writer-secrets`; never a file) (`JIRA_TOKEN`: capitals, digits and underscores). Never put a value in a file, a script, the body or a message, and never ask the user to paste one in the chat. If you need secrets stored before the skill can run, ask for all of them in one `ask_user_for_secret` call (`secrets`, a JSON list of at most 5 with a `name` and `reason` each): one card, a row each. The user types the value in the card, confirms it in a Writer dialog, and Writer keeps it in the system keychain, granted to the agent and nothing else. You never see it: a result names secrets only. `skill_run` hands a run the skill's own declared secrets, never names you give, and the answer has them scrubbed (a value in the output reads as `[JIRA_TOKEN]`). A skill that needs the network or a secret runs only while Python online runs are on in Settings (Agent).

## Ask when unsure

When the target (which sprint, which folder, which account) or a choice is unclear, ask the user with the question tool before you write, and put the answer in the instructions as a rule, not in the script as a constant.

## After creating one

A skill's script starts at the vault root, whatever folder the shell or chat is in, and sees the whole vault as a private copy-on-write copy: `open("Notes/x.md")`, vault-relative paths like your own tools', never `../`. It names no vault path and needs no approval for the vault. After it ends by itself (any exit code) Writer applies every change it made (created, edited, deleted) to the vault and lists what was written, refused and in conflict in the answer; the writes land in the turn's Changes card with Undo. Nothing is applied after a timeout or a stop, nor when the run changed more than 200 files or 50 MiB; `.git`, `.obsidian`, `.writer`, `.agents/skills`, other agents' folders, hidden and secret-named paths are never shown to the script or written; a file the user changed meanwhile is a conflict and is kept. On a machine with no copy-on-write layer the answer says so: the script then still starts at the vault root but reads only the vault files `files` names and writes only paths declared with ` rw` that the user approved.

Tell the user the skill's name and where it lives (the vault or the project folder). It is on for the next chat. If you change a skill the user wrote, say what changed.

## When the tools are missing

If `skill_create`, `skill_update` or `skill_run` are not offered as tools (an organization's policy can keep Writer's MCP server out; Writer says so in the chat), run the same call in the shell Writer started for this chat: `writer skill_run skill=<name> script=<file> args=…`, `writer skill_create …` and `writer skill_update …` with the same `key=value` parameters (`writer help <command>` lists them). The card and the approval are the same. While the tools are offered, use them: the shell command refuses and says so.
