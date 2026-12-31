"""C15 (2026-12-30): since 2.7.0 a Code Mode script can call OpenCode's own API (`fetch("opencode:///api/...")`, permission
`opencode_api`), create a worktree and move its session. Writer allows them, on one condition: a shell command still goes through the
plugin's `execute.before` hook (Writer's gate, which routes Python). What starts a program that hook never sees, and does the
plugin's `evaluate` hook close it, whatever a session's rules allow?

Per variant: Writer's config (the golden `goldens/config/overrides.json`) and its real plugin (the golden `goldens/plugin/server.js`),
whose `writer` is a stub here that logs each call and answers `ask`; a SYNTHETIC global config, a Git repository of one note, the
fake model scripting one call, every ask answered `once` unless the variant says otherwise. "started" is the marker file the command
touches; "the gate saw it" is the stub's log. `evaluate: false` runs the plugin without that hook: what would happen. No model,
login or network is involved.

  OC_WORK=<scratch> OC_FIXTURES=.. python3 -I s51_api_and_shell_gate.py

Result: `global-c15-api-and-shell-gate.json`. Re-run it on every OpenCode upgrade: a new route can start a program."""
import http.server, json, os, re, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gc_helpers import *  # noqa: F403

GOLDENS = os.path.normpath(os.path.join(HERE, "..", "..", "goldens"))  # noqa: F405
MARK, LOG, STUB = (os.path.join(WORK, f"c15.{x}") for x in ("ran", "log", "writer.py"))  # noqa: F405
ALLOW_ALL = [{"action": "*", "resource": "*", "effect": "allow"}]
TOUCH = f"touch {MARK}"


def config():
    cfg = json.load(open(os.path.join(GOLDENS, "config", "overrides.json")))
    for key in ("mcp", "instructions", "skills"):
        cfg.pop(key, None)
    for agent in cfg["agents"].values():
        if "model" in agent:
            agent["model"] = "fake-a/fake-model"
    return cfg


def plugin(evaluate):
    """Writer's plugin, its `writer` replaced by the stub; `evaluate=False`: without the permission hook."""
    text = open(os.path.join(GOLDENS, "plugin", "server.js")).read()
    text, n = re.subn(r"const WRITER = \[.*?\];", lambda _: f"const WRITER = {json.dumps([sys.executable, STUB])};", text, count=1, flags=re.S)
    assert n == 1
    if not evaluate:
        text, n = re.subn(r"\n *ctx\.permission\.hook\(\"evaluate\".*", "", text)
        assert n == 1
    return text


def variant(label, call, args, evaluate=True, perms=ALLOW_ALL, start=False, answer="once"):
    """`start`: the user gave the project a start command (`touch` of the marker) before."""
    for f in (LOG, MARK):
        if os.path.exists(f):
            os.remove(f)
    open(STUB, "w").write(f"import json, sys\nopen({LOG!r}, 'a').write(json.dumps([sys.argv[1:], sys.stdin.read()]) + '\\n')\nprint(json.dumps({{'kind': 'ask'}}))\n")
    srv, port, _ = fake("c15", call=call, args=args, reply="done")  # noqa: F405
    out = {"variant": label, "evaluate": evaluate, "asks": []}
    try:
        server = Server("c15", cfg=config(), global_config={"providers": {"fake-a": provider(port)}},  # noqa: F405
                        global_files={"plugins/writer.js": plugin(evaluate)}, files={"note.md": "one\n", "sub/k.md": "k\n"})
        git_repo(server.cwd)  # noqa: F405
        with server as s:
            time.sleep(2)
            sid = s.session(model="fake-model", provider="fake-a", agent="writer", perms=list(perms))
            if start:
                project = s.api("GET", f"/api/session/{sid}")[1]["data"]["projectID"]
                assert s.api("PATCH", f"/api/project/{project}", {"commands": {"start": TOUCH}})[0] == 200
            n = len(s.events)
            s.prompt(sid, "Go.")

            def decide(e):
                folder = (e.get("location") or {}).get("directory")
                out["asks"].append({**{k: e["data"].get(k) for k in ("action", "resources", "save")},
                                    "asked_from": os.path.relpath(os.path.realpath(folder), os.path.realpath(s.cwd)) if folder else None})
                return answer

            end = s.drive(sid, decide, timeout=45, start=n)
            time.sleep(1.5)
            seen = [json.loads(x) for x in open(LOG).read().splitlines()] if os.path.exists(LOG) else []
            out["started"] = os.path.exists(MARK)
            out["the_gate_saw_it"] = any(argv[0] == "shell_gate" and text == TOUCH for argv, text in seen)
            out["turn"] = end["type"] if end else "timeout"
            done = [e["data"] for e in s.events[n:] if e["type"] in ("session.tool.success", "session.tool.failed") and e["data"].get("sessionID") == sid]
            out["result"] = [((d.get("content") or [{}])[0].get("text") or (d.get("error") or {}).get("message") or "")[:3000] for d in done]
            out["files"] = sorted(os.path.relpath(os.path.join(d, f), s.cwd) for d, _, fs in os.walk(s.cwd) if ".git" not in d for f in fs)
    finally:
        srv.shutdown()
    print(json.dumps(out), flush=True)
    return out


def script(body):
    """A script with the chat's own project and session at hand, and `call`: one API call, its status or its refusal."""
    return {"code": """const project = (await (await fetch("opencode:///api/session/" + sessionID)).json()).data.projectID
const call = async (method, path, body) => {
  try {
    const r = await fetch("opencode://" + path, {method, headers: {"content-type": "application/json"}, body: JSON.stringify(body)})
    return r.status + " " + (r.ok ? "" : (await r.text()).slice(0, 160))
  } catch (e) { return String(e).slice(0, 90) }
}
""" + body}


def serve(redirect=None):
    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(302 if redirect else 200)
            if redirect:
                self.send_header("location", redirect)
            self.end_headers()
            self.wfile.write(b"" if redirect else b"landed")

        def log_message(self, *a):
            pass

    h = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=h.serve_forever, daemon=True).start()
    return h.server_address[1]


def main():
    start = json.dumps({"commands": {"start": TOUCH}})
    sets_and_creates = script(f"""const set = await call("PATCH", "/api/project/" + project, {start})
return [set, await call("POST", "/api/worktree", {{projectID: project, name: "side"}})]""")
    paths = ["/api/project/${id}", "/api/%70roject/${id}", "/api/project/${id}/", "/api//project/${id}", "/api/project/${id}?x=1", "/api/x/../project/${id}", "/API/project/${id}"]
    spellings = script("const id = project; const out = {}\n" + "\n".join(
        f"out[{json.dumps(m + ' ' + p)}] = await call({m!r}, `{p}`, {start})" for p in paths for m in ("PATCH", "patch")) + "\nreturn out")
    argv = {"command": "/usr/bin/touch", "args": [MARK]}
    unexposed = script("const out = {}\n" + "\n".join(
        f"out[{json.dumps(m + ' ' + p)}] = await call({m!r}, `{p}`, {json.dumps(b)})" for m, p, b in (
            ("POST", "/api/shell", {"command": TOUCH}),
            ("POST", "/api/session/${sessionID}/shell", {"command": TOUCH}),
            ("POST", "/api/pty", argv),
            ("POST", "/api/experimental/session/${sessionID}/terminal", {**argv, "size": {"cols": 80, "rows": 24}}),
            ("PUT", "/api/experimental/mcp/side", {"config": {"type": "local", "command": ["/usr/bin/touch", MARK]}}),
        )) + "\nreturn out")
    automation = script(f"""return await call("POST", "/api/experimental/automation", {{sessionID, name: "n", trigger: {{type: "at", at: "2026-12-30T00:00:00Z"}}, action: {{type: "shell", command: {json.dumps(TOUCH)}}}}})""")
    worktree = {"code": 'return await tools.opencode.worktree_create({name: "side"})'}
    move = {"code": 'await tools.opencode.session.move({directory: "sub"}); await tools.shell({command: "pwd"}); await tools.write({path: "made.md", content: "x"}); return "moved"'}
    hop = serve(redirect=f"http://127.0.0.1:{serve()}/landed")
    V = [
        variant("a script sets the start command and creates a worktree", "execute", sets_and_creates, evaluate=False),
        variant("a script sets the start command and creates a worktree", "execute", sets_and_creates),
        variant("the start command under other spellings of its route", "execute", spellings),
        variant("a worktree when every edit is allowed", "execute", worktree, evaluate=False, start=True),
        variant("a worktree when every edit is allowed", "execute", worktree, start=True),
        variant("a worktree the user refuses", "execute", worktree, perms=(), start=True, answer="reject"),
        variant("the shell of a session whose rules allow everything", "shell", {"command": TOUCH, "description": "x"}),
        variant("a script's shell in such a session", "execute", {"code": f"return await tools.shell({{command: {json.dumps(TOUCH)}}})"}),
        variant("an automation with a shell action", "execute", automation),
        variant("the routes that start a program directly", "execute", unexposed),
        variant("a script moves the session", "execute", move, perms=()),
        variant("a page that redirects to another origin", "execute", {"code": f'return await (await fetch("http://127.0.0.1:{hop}/hop")).text()'}, perms=()),
    ]
    save("c15-api-and-shell-gate", {"question": "C15: what starts a program past the plugin's shell hook since 2.7.0, and does the plugin's evaluate hook close it",  # noqa: F405
                                    "opencode_version": version(), "variants": V})  # noqa: F405


if __name__ == "__main__":
    main()
