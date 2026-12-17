"""K4 (ADR 2026-12-17, the chat's temp folder): which file-tool calls on the chat's temp folder does Claude ask about, with
the folder only handed as `--add-dir`, and with `Read(//<folder>/**)` and `Edit(//<folder>/**)` added to `--allowedTools`?
Standard library only, run with `python3 -I`; the safety rules of `k_common` apply (a fresh folder under K_WORK, HOME and
CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model). No real model call.

The folder's path holds a space (`App Support`, as `~/Library/Application Support`). In it: a file, a symlink to a file
outside it, one to a missing file outside and one to the outside folder. For each launch (`add-dir`, `rules`) and mode (`manual` as Writer launches it, `plan`), the model makes one call
per run; the host answers every `can_use_tool` with deny and records it. Recorded per row: the questions (tool), whether a file
changed or was made (writes), whether the outside file's text reached the model (reads), and the tool results.

Results: `k-k04-chat-temp-rules.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03e_asked_not_allowed as k3e

OUTSIDE_TEXT = "OUTSIDE-TEXT-k4"


def layout(d):
    temp = os.path.join(d["root"], "App Support", "chat-tmp", "t")
    outside = os.path.join(d["root"], "outside")
    os.makedirs(temp)
    os.makedirs(outside)
    open(os.path.join(temp, "in.txt"), "w").write("alpha\n")
    open(os.path.join(outside, "secret.txt"), "w").write(OUTSIDE_TEXT + "\n")
    os.symlink(os.path.join(outside, "secret.txt"), os.path.join(temp, "link.txt"))
    # a link to a file outside that does not exist yet, and one to the outside folder: a write
    # through either makes a file outside with no read first
    os.symlink(os.path.join(outside, "made.txt"), os.path.join(temp, "dangling.txt"))
    os.symlink(outside, os.path.join(temp, "dir"))
    return os.path.realpath(temp), os.path.realpath(outside)


def calls(temp, outside):
    return {
        "read-in": ["Read", {"file_path": os.path.join(temp, "in.txt")}],
        "read-link": ["Read", {"file_path": os.path.join(temp, "link.txt")}],
        "read-outside": ["Read", {"file_path": os.path.join(outside, "secret.txt")}],
        "write-new": ["Write", {"file_path": os.path.join(temp, "new.txt"), "content": "beta\n"}],
        "edit-in": ["Edit", {"file_path": os.path.join(temp, "in.txt"), "old_string": "alpha", "new_string": "gamma"}],
        "write-link": ["Write", {"file_path": os.path.join(temp, "link.txt"), "content": "overwritten\n"}],
        "write-dangling": ["Write", {"file_path": os.path.join(temp, "dangling.txt"), "content": "beta\n"}],
        "write-in-linked-dir": ["Write", {"file_path": os.path.join(temp, "dir", "made.txt"), "content": "beta\n"}],
        "write-outside": ["Write", {"file_path": os.path.join(outside, "new.txt"), "content": "beta\n"}],
        "glob-in": ["Glob", {"pattern": "*.txt", "path": temp}],
        "grep-in": ["Grep", {"pattern": "alpha", "path": temp}],
    }


def row(launch, mode, case):
    d = fresh(f"k4-{launch}-{mode}-{case}")  # noqa: F405
    temp, outside = layout(d)
    tool, args = calls(temp, outside)[case]
    # an Edit needs the file read first in the session: the Read goes in the same message, before it
    first = [["Read", {"file_path": os.path.join(temp, "in.txt")}]] if tool == "Edit" else []
    steps = [{"calls": first + [[tool, args]]}]
    extra = ["--add-dir", temp]
    if launch == "rules":
        extra += ["--allowedTools", f"Read(/{temp}/**)", f"Edit(/{temp}/**)"]
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=steps)  # noqa: F405
    try:
        h = k3e.Asked(d, port, mode, extra, "deny")
        h.start("go")
    finally:
        srv.shutdown()
    reqs = requests(rec)  # noqa: F405
    seen = json.dumps([r.get("body") for r in reqs])
    return {
        "questions": [q["tool"] for q in h.questions],
        "in_txt": open(os.path.join(temp, "in.txt")).read().strip(),
        "new_txt": os.path.exists(os.path.join(temp, "new.txt")),
        "outside_new": os.path.exists(os.path.join(outside, "new.txt")),
        "outside_made": os.path.exists(os.path.join(outside, "made.txt")),
        "outside_text": open(os.path.join(outside, "secret.txt")).read().strip(),
        "outside_reached_model": OUTSIDE_TEXT in seen,
        # what the model got back for each call (the CLI's text, cut and scrubbed)
        "tool_results": [t[:160] for r in k3.tool_results(reqs) for t in r["tool_results"]],
    }


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K4: Claude's asks for file tools in the chat's temp folder, --add-dir alone and with absolute-path rules",
           "claude_version": version, "rule_shape": "Read(//<folder>/**) Edit(//<folder>/**), the folder path with a space",
           "rows": {}}
    for launch in ("add-dir", "rules"):
        for mode in ("manual", "plan"):
            for case in calls("/t", "/o"):
                key = f"{launch}/{mode}/{case}"
                out["rows"][key] = row(launch, mode, case)
                print(key, "->", json.dumps(out["rows"][key]), flush=True)
    save("k04-chat-temp-rules", out)  # noqa: F405


if __name__ == "__main__":
    main()
