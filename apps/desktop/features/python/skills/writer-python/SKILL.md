---
name: writer-python
description: Run Python in Writer's sandbox with the run_python tool (or `writer run_python`). Use to compute, parse or transform data, make a quick calculation, or process files of this vault, instead of running python or curl in the shell.
---

# Python in the sandbox

`run_python` runs a script and returns its exit code, stdout and stderr. The script is confined: it has no network, it cannot read the vault or the home folder except the files you list, and the only place it can write is a fresh temporary folder that is deleted afterwards. Nothing it does changes a note.

```sh
writer run_python code='print(sum(range(10)))'
```

## Parameters

- `code`: the script, a whole program (not a REPL line). Print what you need to see.
- `dependencies`: packages, one per line (`numpy>=1.26`). They are installed first, from wheels only, before the script runs with no network; the same list is reused on later runs. The script's own `# /// script` block (PEP 723) works too. Needs `uv`; without it only the standard library is available.
- `files`: vault-relative files or folders the script may read, one per line. They appear read-only under `vault/` in the script's working directory (`open("vault/Notes/data.csv")`), never at their real path. Hidden and secret files are not shared.
- `timeout`: seconds, default 30, at most 300. The script is killed when it runs out.

## Limits to plan for

- Output is capped: the first and last 32 KiB of each stream. Print summaries, not whole tables.
- Nothing is returned except text. A file the script writes is gone when it ends; print what you need, or return it as text and write the note yourself.
- `run_python` has no network. For HTTP and downloads use `run_python_online` (same parameters; urllib, or `requests` in `dependencies`) instead of shell `curl`: it asks the user each time, is not offered until the user enables it in Settings, and is not available on Linux yet. A failed install (offline, unknown package, no wheel) is reported with uv's own message.
- Shell Python is blocked by default: the shell's Python, pip and uv commands are denied, so use `run_python`. The user can allow them in Settings (Shell Python).
- If the tool says uv or Python is missing, or that there is no sandbox, tell the user what it says; do not try to install anything yourself.
