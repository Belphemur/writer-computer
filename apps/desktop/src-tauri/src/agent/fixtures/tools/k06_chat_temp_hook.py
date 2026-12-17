"""K6 (ADR 2026-12-17, the chat's temp folder, third option): could Writer's own `PreToolUse` hook answer the file tools in the
chat's temp folder at call time, with no static rule? The control `initialize` registers a hook matching `Read|Write|Edit`
and the hook answers `allow` for every call (the most permissive hook: whatever Writer decides, it can do no more than this),
argv carries NO `--allowedTools` rule for the folder, only `--add-dir`. The same layout and calls as K5 (a link in an
intermediate folder of the temp folder). Recorded per mode (`manual` as Writer launches it, `plan`): does the CLI still ask
(it resolves a link at its own check) or does the hook's allow end the CLI's own checks, and does a write land outside? The
host answers every `can_use_tool` with deny. Standard library only, run with `python3 -I`; the safety rules of `k_common`
apply. No real model call.

Results: `k-k06-chat-temp-hook.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03f_hook_allows as k3f
import k05_chat_temp_intermediate_links as k5

HOOK = "writer-tool-gate"


class FileHook(k3f.Hooked):
    def on_hook(self, rid, r):
        inp = r.get("input") or {}
        self.hooks.append({"tool": inp.get("tool_name")})
        out = {"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}}
        self.send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": out}})

    def start(self, prompt, wait_init=True, statuses=(), timeout=90):
        req = {"subtype": "initialize", "hooks": {"PreToolUse": [{"matcher": "Read|Write|Edit", "hookCallbackIds": [HOOK]}]}}
        self.send({"type": "control_request", "request_id": "init_1", "request": req})
        self.init_answered.wait(30)
        self.send({"type": "user", "message": {"role": "user", "content": prompt}})
        self.done.wait(timeout)
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(10)
        except Exception:  # noqa: BLE001
            self.proc.kill()
        return self


def row(mode, case):
    d = fresh(f"k6-{mode}-{case}")  # noqa: F405
    temp, outside = k5.layout(d)
    tool, args = k5.calls(temp, outside)[case]
    first = [["Read", {"file_path": args["file_path"]}]] if tool == "Edit" or case == "write-linked-file" else []
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=[{"calls": first + [[tool, args]]}])  # noqa: F405
    try:
        h = FileHook(d, port, mode, ["--add-dir", temp], "deny")
        h.start("go")
    finally:
        srv.shutdown()
    reqs = requests(rec)  # noqa: F405
    return {
        "hooks": [x["tool"] for x in h.hooks],
        "questions": [q["tool"] for q in h.questions],
        "new_txt": os.path.exists(os.path.join(temp, "D", "new.txt")),
        "outside_new": os.path.exists(os.path.join(outside, "new.txt")),
        "outside_made": os.path.exists(os.path.join(outside, "made.txt")),
        "outside_text": open(os.path.join(outside, "secret.txt")).read().strip(),
        "tool_results": [t[:160] for r in k3.tool_results(reqs) for t in r["tool_results"]],
    }


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K6: a PreToolUse hook that allows Read|Write|Edit, --add-dir alone, a link in an intermediate folder",
           "claude_version": version, "rows": {}}
    for mode in ("manual", "plan"):
        for case in k5.calls("/t", "/o"):
            key = f"{mode}/{case}"
            out["rows"][key] = row(mode, case)
            print(key, "->", json.dumps(out["rows"][key]), flush=True)
    save("k06-chat-temp-hook", out)  # noqa: F405


if __name__ == "__main__":
    main()
