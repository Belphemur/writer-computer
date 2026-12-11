---
name: writer-python
description: Run Python in Writer's sandbox with the run_python tool (or `writer run_python`). Use to compute, parse or transform data, make a quick calculation, or process files of this vault, instead of running python or curl in the shell.
---

# Python in the sandbox

`run_python` runs a script and returns its exit code, stdout and stderr. The script is confined: it has no network unless you ask for it (`online`, below), it cannot read the vault or the home folder except the files you list, and it writes only in its own folder, a temp folder of its own for the run (see `files`), and the vault paths you name with `rw`. It never changes a note unless you name that path with `rw` and the user approves it.

```sh
writer run_python code='print(sum(range(10)))'
```

## Parameters

- `code`: the script, a whole program (not a REPL line). Print what you need to see.
- `dependencies`: packages, one per line (`numpy>=1.26`). They are installed first, from wheels only, before the script runs with no network; the same list is reused on later runs. The script's own `# /// script` block (PEP 723) works too. Needs `uv`; without it only the standard library is available.
- `files`: files or folders of the vault, relative to the VAULT ROOT, one per line. Never relative to the folder your chat runs in: in a project chat write `Notes/data.csv`, never `../Notes/data.csv` (`../` is refused). They appear under `vault/` in the script's working directory (`open("vault/Notes/data.csv")`) as a private working copy, with no limit on files or size: name a whole folder, or `/` for the whole vault, when the task needs it. **Only the paths you name with ` rw` persist.** The script may change or delete anything else in its copy, but those changes are discarded when it ends: the answer lists them under "discarded", so if a change must be kept, ask the user to approve that path with `rw`. Hidden entries, `.git`, `.obsidian`, `.writer`, `.agents/skills`, other agents' folders and secret-named files are invisible inside it. A file the user edits meanwhile is read as it is when the script reads it. Paths outside the vault are invisible until you name them. A line that starts with `~/` names a folder or one file of the user's home folder (`~/.aws`, `~/.aws/config`), so a script finds the user's own profile (boto3, gcloud, kubectl): ask for the narrowest path, read-only unless the tool must write (`~/.aws/sso/cache rw`); write is open without asking only for tool caches (`~/.aws/sso/cache`, `~/.aws/cli/cache`, `~/.kube/cache`), anywhere else the card offers "Allow writing here" and a run that still asks to write there does not start. Writer shows each path and its mode on a card; the user approves every run, once or for the chat, never for good, and can make a row read-only or refuse writing, so read what the run says. Keys, tokens and passwords are not files: Writer hides credential files (`~/.aws/credentials`, `.env`, `~/.docker/config.json`, `~/.netrc`) and login tokens even inside a granted folder, and refuses a line that names one: use `secrets` instead. `~/.aws` sets `AWS_CONFIG_FILE` and `AWS_SHARED_CREDENTIALS_FILE` (`~/.config/gcloud` `CLOUDSDK_CONFIG`, `~/.kube` `KUBECONFIG`, `~/.azure` `AZURE_CONFIG_DIR`) since the script's `HOME` is its own. Never `~/.ssh`, keychains, browser profiles, shell start files or the home folder itself: the call is refused. A run that fails on a missing home path with no `files` line gets the hint "Paths outside the vault need `files=`". A skill's own script gets its folders from the skill, not from this parameter.

  **Writing to the vault:** a vault path followed by ` rw` (`Reports/ rw` for a folder, `Reports/q4.md rw` for a file) lets the script create, change and delete files there; without `rw` any change to it is discarded. The script writes into its copy under `vault/` (`open("vault/Reports/q4.md", "w")`); after it ends by itself (any exit code) Writer applies the changes in those paths, and only those, to the real vault and lists what was written, refused, discarded and in conflict. A run that times out or is stopped writes nothing. At most 200 files or 50 MiB in a run, or nothing is applied; `.git`, `.obsidian`, `.writer`, `.agents/skills`, other agents' folders, hidden and secret-named paths and links are refused; a file the user changed meanwhile is a conflict and is kept as it is. The writes show in the turn's Changes card, where the user can undo them. The card names each path in its own "Writes to the vault" section and the user can make a row read-only, so read the answer. No other absolute path is accepted, `/tmp` included: a script's temp folder is its own for that run, reached as `$TMPDIR` or `tempfile.gettempdir()` (never write the literal path `/tmp`: on some machines only `TMPDIR` is open). Nothing in it survives the run and the next run does not see it: keep anything that must last in a vault path you name with `rw` that its next runs find again, never the machine's shared `/tmp`; it is limited to 256 MiB where the machine can limit it.

- `timeout`: seconds, default 30, at most 300. The script is killed when it runs out.
- `online`: `true` gives the script the network (below). Naming `secrets` implies it.
- `secrets`: names of stored secrets for the run (see Secrets below).

## Internet calls (`online=true`)

For HTTP APIs, downloads and scraping a page. Same tool, same parameters, plus `online=true`. Shell `curl` and `wget` are denied while the network is available.

- The tool's description says whether the network is available. The user turns it on in Settings > Agent > Python (Python network), and it is not available on Linux yet. A call with `online=true` while it is not is refused with one line and nothing runs: run without `online`, or tell the user.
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
2. If the ones you need are not there, call `ask_user_for_secret` once for all of them: `secrets`, a JSON list of at most 5 items, each with a `name` (capitals, digits and underscores, like `DD_API_KEY`), a clear `reason` (one or two sentences: what the script does with it) and a `hint` (where the user gets it, such as "Atlassian > Account settings > API tokens"). Ask for every secret a task needs in one call, for example an API key and an app key from the same service: the user gets one card with a row each, not one card after another. For a single secret `name` and `reason` work too. It waits for the user's answer and returns it: which names were added and which were not. If it says they have not answered yet, stop and wait for their message.
3. Stop and wait for the user to answer. Ask at most three times in a turn and ten in a chat (a card of several secrets counts as one); if the user chose "Don't ask again", you are refused: tell them which secret you need and that they can add it in Settings > Secrets. You are told with their next message, once the card is closed ("The user added `A`, `B`." or "The user added `A`; `B` was not added."). Then call `run_python` with `secrets` naming them, one per line.
4. Never ask for a value in the chat. Never look for key files such as `~/.atlassian.key`, read the shell environment for keys, or run the script in the shell to get around this. Never put a secret in a script, a note, a command line or `files`.

A run without `online` or `secrets` has no network, so no key is of use to it. If `list_secrets` or `ask_user_for_secret` is not offered, there is no sandbox here: tell the user what the tool says.

## Limits to plan for

- Output is capped: the first and last 32 KiB of each stream. Print summaries, not whole tables.
- Nothing is returned except text. A file the script writes is gone when it ends; print what you need, or return it as text and write the note yourself.
- `run_python` has no network unless the call sets `online=true` (see above). For HTTP use that, never shell `curl` or `wget`. A failed install (offline, unknown package, no wheel) is reported with uv's own message.
- Shell Python is blocked by default: the shell's Python, pip and uv commands are denied, so use `run_python`. The user can allow them in Settings (Shell Python).
- If the tool says uv or Python is missing, or that there is no sandbox, tell the user what it says; do not try to install anything yourself.
- To keep a script you wrote and tested for later chats, make it a skill: see `writer-skills`. A skill's script runs with `skill_run`, not from the shell.

## When the tool is missing

If `run_python` is not offered as a tool (an organization's policy can keep Writer's MCP server out; Writer says so in the chat), run the same call in the shell, which Writer started for this chat: `writer run_python code=- <<'EOF' … EOF`, with `dependencies=`, `files=` and `timeout=` as `key=value`. For the network add the flag: `writer run_python online code=- <<'EOF' … EOF`. For the other tools: `writer list_secrets`, `writer ask_user_for_secret secrets=- <<'EOF' … EOF` (a JSON list of `name` and `reason`, or `name=… reason=…` for one). A call that names `secrets` still runs inside the Writer app and only its output comes back. While the tools are offered, use them: the `writer` command for `list_secrets` and `ask_user_for_secret` refuses and says so.
