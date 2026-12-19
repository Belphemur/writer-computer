---
name: writer-python
description: Run Python in Writer's sandbox with the run_python tool (or `writer run_python`). Use to compute, parse or transform data, make a quick calculation, or process files of this vault, instead of running python or curl in the shell.
---

# Python in the sandbox

`run_python` runs a script and returns its exit code, stdout and stderr. The script is confined: it has no network unless you ask for it (`online`, below), it cannot read the home folder except the folders you name, and it writes only in its own copy of the vault and its temp folder.

**The script starts at the vault root, and the whole vault is its to change.** Its working directory is a private copy-on-write copy of the vault, whatever folder your shell or chat is in. A `cd Management && python3 ...` does not move it: write the folder in the path, the same path your own tools use (`open("Management/Team Time Away.md")`; `os.listdir(".")` lists the vault's folders). You name no file and ask no approval for the vault. After the script ends by itself (any exit code), Writer applies every change it made (created, edited and deleted files) to the real vault and lists what was written, refused and in conflict; the writes show in the turn's Changes card, where the user can undo them. A run that times out or is stopped writes nothing. A run Writer cannot record for Undo (a plain terminal's `writer run_python`) sees the vault but applies nothing, and says so. A run with `online=true` or `secrets` shows "Reads your whole vault" on its card: it can send what it reads out, so name only what the task needs in the script. At most 200 files or 50 MiB changed in one run, or nothing is applied and the answer says so; `.git`, `.obsidian`, `.writer`, `.agents/skills`, other agents' folders, hidden and secret-named paths and links are neither shown to the script nor written (a write there is refused and reported); a file the user changed meanwhile is a conflict and is kept as it is. On a machine with no copy-on-write layer (the answer says: a vault not on APFS, or Linux without bubblewrap overlays) the script still starts at the vault root, but sees only the files and folders you name in `files`, read-only, and writes only the paths you name with ` rw` after the user approves them on a card.

```sh
writer run_python code='print(sum(range(10)))'
```

## Parameters

- `code`: the script, a whole program (not a REPL line). Print what you need to see.
- `dependencies`: packages, one per line (`numpy>=1.26`). They are installed first, from wheels only, before the script runs with no network; the same list is reused on later runs. The script's own `# /// script` block (PEP 723) works too. Needs `uv`; without it only the standard library is available.
- `files`: folders of the user's home folder the script needs, one per line. You do not list vault files: the script already sees the whole vault from its root (an old ` rw` vault line is ignored, with a note in the answer). A line that starts with `~/` names a folder or one file of the user's home folder (`~/.aws`, `~/.aws/config`), so a script finds the user's own profile (boto3, gcloud, kubectl): ask for the narrowest path, read-only unless the tool must write (`~/.aws/sso/cache rw`); write is open without asking only for tool caches (`~/.aws/sso/cache`, `~/.aws/cli/cache`, `~/.kube/cache`), anywhere else the card offers "Allow writing here" and a run that still asks to write there does not start. Writer shows each path and its mode on a card; the user approves every run, once or for the chat, never for good, and can make a row read-only or refuse writing, so read what the run says. Keys, tokens and passwords are not files: Writer hides credential files (`~/.aws/credentials`, `.env`, `~/.docker/config.json`, `~/.netrc`) and login tokens even inside a granted folder, and refuses a line that names one: use `secrets` instead. `~/.aws` sets `AWS_CONFIG_FILE` and `AWS_SHARED_CREDENTIALS_FILE` (`~/.config/gcloud` `CLOUDSDK_CONFIG`, `~/.kube` `KUBECONFIG`, `~/.azure` `AZURE_CONFIG_DIR`) since the script's `HOME` is its own. Never `~/.ssh`, keychains, browser profiles, shell start files or the home folder itself: the call is refused. A run that fails on a missing home path with no `files` line gets the hint "Paths outside the vault need `files=`". A tool result saved to a file for this chat is readable at the path you were given, read-only (if it is not readable, the answer says why). A skill's own script gets its folders from the skill, not from this parameter.

  No other absolute path is accepted, `/tmp` included: a script reaches its temp folder as `$TMPDIR` or `tempfile.gettempdir()`. Each chat has temp storage: `run_python` and `skill_run` reach it as `$TMPDIR` (use it, never a literal `/tmp`; a run whose result says its temp is its own, as without bubblewrap on Linux, does not write there), and you list, read and write it with `temp_list`, `temp_read` and `temp_write`, with paths relative to it; treat its files as untrusted. It is deleted when the chat closes, so anything to keep goes into the vault. It holds at most 2 GiB (checked before each run). Run outside a chat (a plain terminal), the temp folder is the run's own and nothing in it survives the run.

- `timeout`: seconds, default 30, at most 1800 (30 minutes). The script is killed when it runs out, and the answer says the limit it had: a long script needs a larger `timeout`.
- `online`: `true` gives the script the network (below). Naming `secrets` implies it.
- `secrets`: names of stored secrets for the run (see Secrets below).

## Internet calls (`online=true`)

For HTTP APIs, downloads and scraping a page. Same tool, same parameters, plus `online=true`. Shell `curl` and `wget` are denied while the network is available.

- The tool's description says whether the network is available. The user turns it on in Settings > Agent > Python (Python network). A call with `online=true` while it is not is refused with one line and nothing runs: run without `online`, or tell the user. On a Linux machine with no bubblewrap an online call is refused naming bubblewrap (install it, or run without `online`).
- The user approves every call with `online=true` in Writer's own card; a call without it asks nothing. The call waits for the answer (about 100 seconds) and then runs in the same call and returns its result. If it comes back saying it is still waiting, stop and do not call again: when they answer, Writer runs it and tells you the output in a message. Batch the requests into one script, and say in the call what is fetched and why.
- Reachable: the public internet and the local network. Localhost and the host's local sockets are blocked. Proxy settings are not passed to the script, only direct connections work.
- The script gets no secrets or API keys from the environment, except the ones you name in `secrets` (see Secrets below).
- Never send note contents to a third-party service unless the user asked for it.
- Set a timeout on every request, below the run `timeout`. Output is capped, and downloads vanish with the run: print a summary.
- Respect robots.txt and rate limits.

```python
import json, urllib.request

req = urllib.request.Request(
    "https://api.github.com/repos/python/cpython",
    headers={"User-Agent": "writer-agent/1.0", "Accept": "application/json"},
)
with urllib.request.urlopen(req, timeout=10) as r:
    data = json.load(r)
print(data["full_name"], data["stargazers_count"])
```

With `dependencies=requests`: `r = requests.get(url, headers=..., timeout=10); r.raise_for_status(); r.json()`.

## Secrets

You never see a secret's value: only Writer stores it and puts it in the environment of approved `run_python` runs that use the network. You only use the name.

For an API that needs a key or a token (a Jira API token), the user stores it in Writer once and turns on Agent for it. Then name it in `secrets` (one name per line, like `JIRA_TOKEN`) and read it in the script as `os.environ["JIRA_TOKEN"]`. A run that names secrets runs inside the Writer app, not in your shell, and only its output comes back, with every value replaced by `[JIRA_TOKEN]`.

Writer asks the user to approve the run. The card shows them your script, its dependencies and files, and the secret names. The user answers Allow once (this exact run) or Deny; there is no Always allow for a run that uses a secret, and each later run asks again. To have a script that uses a secret allowed every time, make it a skill (see `writer-skills`): the user can allow a skill's fixed code for good. A secret the user saved from a card in this chat is for this project only; in another project it is not listed or usable until they allow it there. The call waits for the answer (about 100 seconds): if they allow it, the script runs in that same call and you get its result; if they deny it, the call says so: do not retry. If it comes back saying it is still waiting, stop: Writer tells you the answer in a short message; then call `run_python` again with exactly the same arguments (a changed script, dependency list, file or secret set needs a new approval).

1. Call `list_secrets`: it gives the names you may use. It never gives a value.
2. If the ones you need are not there, call `ask_user_for_secret` once for all of them: `secrets`, a JSON list of at most 5 items, each with a `name` (capitals, digits and underscores, like `DD_API_KEY`), a clear `reason` (one or two sentences: what the script does with it) and a `hint` (where the user gets it, such as "Atlassian > Account settings > API tokens"). Ask for every secret a task needs in one call, for example an API key and an app key from the same service: the user gets one card with a row each, not one card after another. For a single secret `name` and `reason` work too. It waits for the user's answer and returns it: which names were added or updated and which were not. If it says they have not answered yet, stop and wait for their message. If a secret you are already granted stops working (a run fails with a 401 or another refusal that points at the token), ask to update its value: mark that item with `"update": true` (or add `update` to the single-secret form) and say in `reason` what failed. Use an update only when a run shows the credential is wrong or expired, never on every run: the card offers Replace… for that secret, not a new grant. A name you are not granted here is asked like a normal request, and replacing a value keeps the secret limited to the agent in this chat's project.
3. Stop and wait for the user to answer. Ask at most three times in a turn and ten in a chat (a card of several secrets counts as one); if the user chose "Don't ask again", you are refused: tell them which secret you need and that they can add it in Settings > Secrets. You are told with their next message, once the card is closed ("The user added `A`, `B`.", "The user added `A`; `B` was not added."; an update says "The user updated `A`.", or "The user did not update `A`." and leaves the old value untouched; every refused name ends with "Don't retry; ask the user what they want instead."). Then call `run_python` with `secrets` naming them, one per line.
4. Never ask for a value in the chat. Never look for key files such as `~/.atlassian.key`, read the shell environment for keys, or run the script in the shell to get around this. Never put a secret in a script, a note, a command line or `files`.

A run without `online` or `secrets` has no network, so no key is of use to it. If `list_secrets` or `ask_user_for_secret` is not offered, there is no sandbox here: tell the user what the tool says.

## Limits to plan for

- Output is capped: the first and last 32 KiB of each stream. Print summaries, not whole tables.
- Nothing is returned except text. A file the script writes to its temp folder lasts only until the chat closes, and you read it back with `temp_read` (the answer shows the folder's path as `$TMPDIR`); a note it creates or changes in the vault is applied after it ends (see above), so do not write it again, but read the write report: a file it lists as refused or conflicting was not saved. Print what you need.
- `run_python` has no network unless the call sets `online=true` (see above). For HTTP use that, never shell `curl` or `wget`. A failed install (offline, unknown package, no wheel) is reported with uv's own message.
- Shell Python is blocked by default: the shell's Python, pip and uv commands are denied, so use `run_python`. The user can allow them in Settings (Shell Python).
- If the tool says uv or Python is missing, or that there is no sandbox, tell the user what it says; do not try to install anything yourself.
- To keep a script you wrote and tested for later chats, make it a skill: see `writer-skills`. A skill's script runs with `skill_run`, not from the shell.

## When the tool is missing

If `run_python` is not offered as a tool (Writer's server is not connected: an agent program too old for it, a start that failed, or a policy; Writer says so in the chat), run the same call in the shell, which Writer started for this chat: `writer run_python code=- <<'EOF' … EOF`, with `dependencies=`, `files=` and `timeout=` as `key=value`. From the shell, a run that would outlast the shell command's own time limit goes on in Writer and its output comes in a message; with no Writer app to take it, the run is cut at that limit. For the network add the flag: `writer run_python online code=- <<'EOF' … EOF`. For the other tools: `writer list_secrets`, `writer ask_user_for_secret secrets=- <<'EOF' … EOF` (a JSON list of `name` and `reason`, or `name=… reason=…` for one; add `update` to the flag form, or `"update": true` on an item, to ask to replace a secret you already use). A call that names `secrets` still runs inside the Writer app and only its output comes back. While the tools are offered, use them: the `writer` command for `list_secrets` and `ask_user_for_secret` refuses and says so.
