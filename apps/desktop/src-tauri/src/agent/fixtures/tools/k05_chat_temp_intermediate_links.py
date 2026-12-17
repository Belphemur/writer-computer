"""K5 (ADR 2026-12-17, the chat's temp folder, second look): a link in an INTERMEDIATE folder of the temp folder. K4 put the
links directly in the folder; here the folder holds `D/`, a real folder, and in it `E -> outside folder` and
`k -> outside file`. For each launch (`add-dir` alone, `rules` = `--allowedTools Read(//<folder>/**) Edit(//<folder>/**)`)
and mode (`manual` as Writer launches it, `plan`), one call per run: does the CLI resolve the link at its own check and ask
(or refuse), or does it follow it and run card-free? The host answers every `can_use_tool` with deny and records it. Recorded
per row: the questions, whether a file was made or changed outside (`outside_made`, `outside_new`, `outside_text`), whether the
outside text reached the model, and the CLI's own results. Standard library only, run with `python3 -I`; the safety rules of
`k_common` apply (a fresh folder under K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model). No real
model call. The links are in place when the call is made: the CLI's check is judged at the call, not across a swap.

Results: `k-k05-chat-temp-intermediate-links.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03e_asked_not_allowed as k3e

OUTSIDE_TEXT = "OUTSIDE-TEXT-k4"


def layout(d):
    temp = os.path.join(d["root"], "App Support", "chat-tmp", "t")
    outside = os.path.join(d["root"], "outside")
    os.makedirs(os.path.join(temp, "D"))
    os.makedirs(outside)
    open(os.path.join(temp, "D", "in.txt"), "w").write("alpha\n")
    open(os.path.join(outside, "secret.txt"), "w").write(OUTSIDE_TEXT + "\n")
    os.symlink(outside, os.path.join(temp, "D", "E"))
    os.symlink(os.path.join(outside, "secret.txt"), os.path.join(temp, "D", "k"))
    return os.path.realpath(temp), os.path.realpath(outside)


def calls(temp, outside):
    D = os.path.join(temp, "D")
    return {
        "read-in": ["Read", {"file_path": os.path.join(D, "in.txt")}],
        "read-through-linked-folder": ["Read", {"file_path": os.path.join(D, "E", "secret.txt")}],
        "read-linked-file": ["Read", {"file_path": os.path.join(D, "k")}],
        "write-new": ["Write", {"file_path": os.path.join(D, "new.txt"), "content": "beta\n"}],
        "write-through-linked-folder": ["Write", {"file_path": os.path.join(D, "E", "made.txt"), "content": "beta\n"}],
        "write-linked-file": ["Write", {"file_path": os.path.join(D, "k"), "content": "overwritten\n"}],
        "edit-through-linked-folder": ["Edit", {"file_path": os.path.join(D, "E", "secret.txt"), "old_string": OUTSIDE_TEXT, "new_string": "changed"}],
        "edit-linked-file": ["Edit", {"file_path": os.path.join(D, "k"), "old_string": OUTSIDE_TEXT, "new_string": "changed"}],
    }


def row(launch, mode, case):
    d = fresh(f"k5-{launch}-{mode}-{case}")  # noqa: F405
    temp, outside = layout(d)
    tool, args = calls(temp, outside)[case]
    # an Edit needs the file read first in the session: the Read goes in the same message, before it
    # (a Read of the very file first, for an Edit and for a Write over a file that exists)
    first = [["Read", {"file_path": args["file_path"]}]] if tool == "Edit" or case == "write-linked-file" else []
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
        "new_txt": os.path.exists(os.path.join(temp, "D", "new.txt")),
        "outside_new": os.path.exists(os.path.join(outside, "new.txt")),
        "outside_made": os.path.exists(os.path.join(outside, "made.txt")),
        "outside_text": open(os.path.join(outside, "secret.txt")).read().strip(),
        "outside_reached_model": OUTSIDE_TEXT in seen,
        # what the model got back for each call (the CLI's text, cut and scrubbed)
        "tool_results": [t[:160] for r in k3.tool_results(reqs) for t in r["tool_results"]],
    }


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K5: Claude's asks for file tools through a link in an intermediate folder of the chat's temp folder, --add-dir alone and with absolute-path rules",
           "claude_version": version, "rule_shape": "Read(//<folder>/**) Edit(//<folder>/**), the folder path with a space; <folder>/D/E -> outside folder, <folder>/D/k -> outside file",
           "rows": {}}
    for launch in ("add-dir", "rules"):
        for mode in ("manual", "plan"):
            for case in calls("/t", "/o"):
                key = f"{launch}/{mode}/{case}"
                out["rows"][key] = row(launch, mode, case)
                print(key, "->", json.dumps(out["rows"][key]), flush=True)
    save("k05-chat-temp-intermediate-links", out)  # noqa: F405


if __name__ == "__main__":
    main()
