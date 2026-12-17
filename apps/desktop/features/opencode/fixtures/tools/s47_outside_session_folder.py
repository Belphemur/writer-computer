"""C11 (ADR 2026-12-17, the chat's temp folder): what does the server ask when a tool works on a folder outside the
session's directory? Writer answers `once` an edit of a file in the chat's temp folder and a read-only shell command in it
(`modes::writes_only_temp`, `modes::reads_only`); this records the asks the server really sends, so those answers match.

Run like s38..s46 (`gc_helpers`): a SYNTHETIC global config, HOME and the XDG homes moved into the work folder, the provider
on the local fake model (`shared/capture/fake_model.py`), Writer's config shape (`writer_cfg`: `*: ask`, the writer agent
reading). The "temp folder" is a folder of the work folder beside the session's directory, its path with a space. Per
variant the fake model makes one call; every ask is recorded (action, resources, save, the metadata's keys) and answered
`once`; then what happened to the file and how the turn ended.

Results: `global-c11-outside-session-folder.json` (scrubbed by `gc_helpers.save`). Nothing here changes Writer."""
import json, os, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gc_helpers import *  # noqa: F403


def variant(label, call, args, temp):
    srv, port, rec = fake("c11", call=call, args=args, reply="done")  # noqa: F405
    glob = {"providers": {"fake-a": provider(port)}}  # noqa: F405
    out = {"variant": label, "tool": call}
    try:
        with Server("c11", cfg=writer_cfg(), global_config=glob, files={"notes.md": "alpha\n"}) as s:  # noqa: F405
            time.sleep(1)
            sid = s.session(model="fake-model", provider="fake-a", agent="writer", perms=[])
            n = len(s.events)
            s.prompt(sid, "Go.")
            asks = []

            def decide(e):
                d = e["data"]
                if not asks:
                    # what the server had said of the call before its first ask (is its input known?)
                    out["before_first_ask"] = [
                        {"type": x["type"], "tool": x["data"].get("tool") or x["data"].get("name"),
                         "input_keys": sorted((x["data"].get("input") or {}).keys()) if isinstance(x["data"].get("input"), dict) else None}
                        for x in s.events[n:] if x["type"].startswith("session.tool.") and x is not e
                    ]
                asks.append({"action": d.get("action"), "resources": d.get("resources"), "save": d.get("save"),
                             "metadata_keys": sorted((d.get("metadata") or {}).keys()),
                             "source": sorted((d.get("source") or {}).keys())})
                return "once"
            end = s.drive(sid, decide, timeout=60, start=n)
            time.sleep(1)
            out["asks"] = asks
            out["turn"] = end["type"] if end else "timeout"
            out["tool_states"] = [
                {"tool": (e["data"].get("tool") or e["data"].get("name")), "type": e["type"]}
                for e in s.events[n:] if e["type"].startswith("session.tool.") and not e["type"].endswith(".delta")
            ]
    finally:
        srv.shutdown()
    out["a.txt"] = open(os.path.join(temp, "a.txt")).read().strip()
    out["new.txt"] = os.path.exists(os.path.join(temp, "new.txt"))
    out["outside_made"] = os.path.exists(os.path.join(os.path.dirname(temp), "outside", "made.txt"))
    print(label, "->", json.dumps({k: out[k] for k in ("asks", "turn", "a.txt", "new.txt")}), flush=True)
    return out


def main():
    temp = os.path.join(WORK, "App Data", "chat-tmp", "t")  # noqa: F405
    os.makedirs(temp, exist_ok=True)
    temp = os.path.realpath(temp)
    open(os.path.join(temp, "a.txt"), "w").write("alpha\n")
    a, new = os.path.join(temp, "a.txt"), os.path.join(temp, "new.txt")
    # a folder outside the temp folder, linked from it: what is asked for a call through the link?
    outside = os.path.join(os.path.dirname(temp), "outside")
    os.makedirs(outside, exist_ok=True)
    open(os.path.join(outside, "secret.txt"), "w").write("outside\n")
    if not os.path.lexists(os.path.join(temp, "dir")):
        os.symlink(outside, os.path.join(temp, "dir"))
    # a link to a FILE outside, placed directly in the temp folder: what is asked for a read of it?
    if not os.path.lexists(os.path.join(temp, "k")):
        os.symlink(os.path.join(outside, "secret.txt"), os.path.join(temp, "k"))
    version = subprocess.run([os.environ.get("OPENCODE_BIN") or "opencode", "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    R = {"question": "C11: the asks of a file tool and a read-only shell command on a folder outside the session's directory",
         "opencode_version": version, "variants": [
             variant("write a new file there", "write", {"path": new, "content": "beta\n"}, temp),
             variant("edit a file there", "edit", {"path": a, "oldString": "alpha", "newString": "gamma"}, temp),
             variant("read a file there", "read", {"path": a}, temp),
             variant("a read-only shell command there", "shell", {"command": f"cat '{a}'", "description": "read"}, temp),
             variant("read through a link there to a folder outside", "read", {"path": os.path.join(temp, "dir", "secret.txt")}, temp),
             variant("write through a link there to a folder outside", "write", {"path": os.path.join(temp, "dir", "made.txt"), "content": "x\n"}, temp),
             variant("read a link there to a file outside", "read", {"path": os.path.join(temp, "k")}, temp),
         ]}
    save("c11-outside-session-folder", R)  # noqa: F405


if __name__ == "__main__":
    main()
