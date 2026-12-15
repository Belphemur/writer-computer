"""K3e (ADR 2026-12-15, the lead's F2 decision): Writer's read tools are no longer in `--allowedTools` for an in-process
chat; each call is asked over the permission channel (`--permission-prompt-tool stdio`, `can_use_tool`) and Writer
answers it. Standard library only, run with `python3 -I`; the safety rules of `k_common` apply (a fresh folder under
K_WORK, HOME and CLAUDE_CONFIG_DIR inside it, a dummy key, the local fake model). No real model call.

- `modes`: in each permission mode Writer launches (`manual`, `acceptEdits`, `plan`, `auto`, `dontAsk`), the model calls
  `mcp__writer__search`; the host answers every `can_use_tool` with allow. Recorded: which tools were asked about, whether
  the call reached the in-process server, and what the model got back.
- `subagent`: a sub-agent defined with `--agents` whose only tool is `mcp__writer__search` calls it: is it asked the same way?
- `parallel`: two read calls in one message, the host answering the first question 1 s late: are both still in flight at
  once, and does each result reach its own call?
- `foreign-*`: K3d again without the allow rules (the person's stdio `writer` beside a Writer server that errs, refuses or
  is not named): the person's server is now asked about; the host answers deny and records whether it ran.

Results: `k-k03e-asked-not-allowed.json` (scrubbed). Nothing here changes Writer."""
import json, os, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from k_common import *  # noqa: F403
import k03_in_process as k3
import k03c_foreign_writer as k3c
import k03d_unregistered_writer as k3d

SEARCH = k3c.TOOL("search")
TAGS = k3c.TOOL("tags")


class Asked(k3d.Host):
    """The K3d host, started with Writer's argv shape (mode, the stdio permission prompt, no `mcp__writer__` allow rule),
    answering each `can_use_tool` itself."""

    def __init__(self, d, port, mode, extra=(), answer="allow", delay_first=0.0, hold_for=1, kind="ours"):
        self.mode, self.init_delay, self.never_init, self.status, self.asked, self.allowed = kind, 0.0, False, [], [], True
        self.questions, self.answer, self.delay_first, self.linger = [], answer, delay_first, 0.0
        self.proc = subprocess.Popen(  # noqa: F405
            [BIN, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",  # noqa: F405
             "--no-session-persistence", "--permission-mode", mode, "--permission-prompt-tool", "stdio",
             "--allowedTools", "Agent", *extra],
            cwd=d["cwd"], env=env(d, f"http://127.0.0.1:{port}"), stdin=subprocess.PIPE, stdout=subprocess.PIPE,  # noqa: F405
            stderr=subprocess.PIPE, text=True, bufsize=1)
        self.lock = threading.Lock()
        self.lines, self.mcp, self.calls_open = [], [], []
        self.in_flight_max, self.hold_for, self.tools, self.held_since = 0, hold_for, [SEARCH, TAGS], None
        self.init_answered, self.done, self.t0 = threading.Event(), threading.Event(), time.time()
        threading.Thread(target=self.read, daemon=True).start()
        threading.Thread(target=self.release_on_timeout, daemon=True).start()

    def read(self):
        orig = self.lines
        def watch():
            seen = 0
            while not self.done.is_set():
                time.sleep(0.02)
                for v in orig[seen:]:
                    r = v.get("request") or {}
                    if v.get("type") == "control_request" and r.get("subtype") == "can_use_tool":
                        self.on_question(v["request_id"], r)
                seen = len(orig)
        threading.Thread(target=watch, daemon=True).start()
        k3.Host.read(self)

    def start(self, prompt, wait_init=True, statuses=(), timeout=90):
        # the K3d start, then a little time before stdin closes: a sub-agent's question can come after the
        # main turn's first `result`, and a closed stdin would abort its answer (a probe artifact, not the CLI)
        done = self.done
        class Late:
            def wait(_, t=None):
                done.wait(t)
                time.sleep(self.linger)
            def set(_):
                done.set()
            def is_set(_):
                return done.is_set()
        self.done = Late()
        try:
            return super().start(prompt, wait_init, statuses, timeout)
        finally:
            self.done = done

    def on_question(self, rid, r):
        n = len(self.questions)
        self.questions.append({"tool": r.get("tool_name"), "agent": bool(r.get("agent_id") or r.get("parent_tool_use_id")),
                               "t": round(time.time() - self.t0, 2)})
        def go():
            if self.answer == "allow":
                resp = {"behavior": "allow", "updatedInput": r.get("input") or {}}
            else:
                resp = {"behavior": "deny", "message": "no"}
            self.send({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": resp}})
        if n == 0 and self.delay_first:
            threading.Timer(self.delay_first, go).start()
        else:
            go()


def facts(h, rec, marker=None):
    init = next((v for v in h.lines if v.get("type") == "system" and v.get("subtype") == "init"), None)
    answered = []
    for r in [r for r in k3.tool_results(requests(rec)) if r["tool_results"]]:  # noqa: F405
        for t in r["tool_results"]:
            answered.append("foreign" if k3c.FOREIGN in t else "writer" if k3c.OURS in t else t[:300])
    out = {
        "init_writer_tools": sorted(t for t in (init or {}).get("tools") or [] if str(t).startswith("mcp__writer__")),
        "questions": [q["tool"] for q in h.questions],
        "writer_side_calls": len([m for _, who, m in h.mcp if who == "cli" and m["request"]["message"].get("method") == "tools/call"]),
        "in_flight_max": h.in_flight_max,
        "answered_by": answered,
        "result": next(({"subtype": v.get("subtype"), "is_error": v.get("is_error")} for v in h.lines if v.get("type") == "result"), None),
    }
    if marker is not None:
        out["foreign_side_calls"] = sum(1 for m in marks(marker) if m.get("event") == "tools/call")  # noqa: F405
    return out


def run(name, mode, steps, extra=(), kind="ours", answer="allow", delay_first=0.0, hold_for=1, foreign=False, linger=0.0):
    d = fresh("k3e-" + name)  # noqa: F405
    marker = None
    if foreign:
        marker = os.path.join(d["root"], "user-marker.jsonl")
        script = os.path.join(d["root"], "user_server.py")
        open(script, "w").write(k3c.FOREIGN_SERVER)
        write_user_servers(d, {"writer": {"command": sys.executable, "args": ["-I", script, marker]}})  # noqa: F405
    rec = os.path.join(d["root"], "fm.jsonl")
    srv, port = fake_model.start(rec, reply="done", keep_body=True, steps=steps)  # noqa: F405
    try:
        h = Asked(d, port, mode, extra, answer, delay_first, hold_for, kind)
        h.linger = linger
        h.start("go")
    finally:
        srv.shutdown()
    return facts(h, rec, marker)


def main():
    version = subprocess.run([BIN, "--version"], capture_output=True, text=True).stdout.strip()  # noqa: F405
    out = {"question": "K3e: Writer's read tools asked per call instead of allowed by argv", "claude_version": version, "modes": {}}
    one = [{"calls": [["mcp__writer__search", {}]]}]
    for mode in ("manual", "acceptEdits", "plan", "auto", "dontAsk"):
        out["modes"][mode] = run("mode-" + mode, mode, one)
        print(mode, "->", json.dumps(out["modes"][mode]))
    agents = {"probe-agent": {"description": "Probe agent.", "prompt": "Call the search tool.", "tools": ["mcp__writer__search"]}}
    steps = [{"calls": [["Agent", {"description": "probe", "prompt": "search", "subagent_type": "probe-agent"}]]},
             {"calls": [["mcp__writer__search", {}]]}]
    out["subagent"] = run("subagent", "manual", steps, extra=["--agents", json.dumps(agents)], linger=8.0)
    print("subagent ->", json.dumps(out["subagent"]))
    two = [{"calls": [["mcp__writer__search", {}], ["mcp__writer__tags", {}]]}]
    out["parallel"] = run("parallel", "manual", two, delay_first=1.0, hold_for=2)
    print("parallel ->", json.dumps(out["parallel"]))
    for kind in ("mcp-init-error", "mcp-init-refused", "no-sdk-servers"):
        out["foreign-" + kind] = run("foreign-" + kind, "manual", two, kind=kind, answer="deny", foreign=True)
        print("foreign-" + kind, "->", json.dumps(out["foreign-" + kind]))
    save("k03e-asked-not-allowed", out)  # noqa: F405


if __name__ == "__main__":
    main()
