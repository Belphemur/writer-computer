"""C13 (2026-12-30, the 2.7.0 move): 2.7.0 removes the `webfetch` tool. A page is read with `fetch()` inside a Code Mode
script (`execute`), still under the `webfetch` permission, and a script can call OpenCode's own API with
`fetch("opencode:///api/...")` under the new `opencode_api` permission. What does Writer see, and what holds?

Per variant: Writer's real config (the golden `goldens/config/file.json`, without its MCP server and vault paths) and, for
Plan, its real session rules (`goldens/config/modes.json`), a Git repository of one note as the folder, a SYNTHETIC global config (HOME and the XDG homes in the work folder), the provider on the local fake model, one `execute`
call with the variant's script, every ask answered `once`. The page fetched is a local HTTP server on 127.0.0.1. Recorded:
the tools the model is offered, every ask as it arrives (action, resources, metadata, save), the rows of the script
(`metadata.toolCalls`), the script's result and what changed on disk. No model, login, network or real file is involved.

  OC_WORK=<scratch> OC_FIXTURES=.. python3 -I s49_code_mode_web.py

Result: `global-c13-code-mode-web.json` (scrubbed by `gc_helpers.save`)."""
import http.server, json, os, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gc_helpers import *  # noqa: F403

GOLDENS = os.path.normpath(os.path.join(HERE, "..", "..", "goldens", "config"))  # noqa: F405


class Page(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        body = b"a page"
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_POST = do_GET


def config():
    """Writer's config as the app writes it."""
    cfg = json.load(open(os.path.join(GOLDENS, "file.json")))
    for key in ("mcp", "instructions", "skills"):
        cfg.pop(key, None)
    for agent in cfg["agents"].values():
        if "model" in agent:
            agent["model"] = "fake-a/fake-model"
    return cfg


def plan():
    return json.load(open(os.path.join(GOLDENS, "modes.json")))["plan"]["sessionRules"]


def variant(label, script, perms=()):
    srv, port, rec = fake("c13", call="execute", args={"code": script}, reply="done")  # noqa: F405
    out = {"variant": label, "script": script}
    try:
        server = Server("c13", cfg=config(), global_config={"providers": {"fake-a": provider(port)}}, files={"note.md": "one\n"})  # noqa: F405
        git_repo(server.cwd)  # noqa: F405
        with server as s:
            time.sleep(1)
            sid = s.session(model="fake-model", provider="fake-a", agent="writer", perms=list(perms))
            n = len(s.events)
            s.prompt(sid, "Go.")
            asks = []

            def decide(e):
                asks.append({k: e["data"].get(k) for k in ("action", "resources", "save", "metadata", "source")})
                return "once"

            end = s.drive(sid, decide, timeout=60, start=n)
            out["offered"] = offered(rec).get("tools")  # noqa: F405
            out["asks"] = asks
            out["turn"] = end["type"] if end else "timeout"
            out["rows"], out["result"] = [], None
            for e in s.events[n:]:
                d = e.get("data", {})
                if e["type"] in ("session.tool.success", "session.tool.failed") and d.get("sessionID") == sid:
                    out["rows"] = (d.get("metadata") or {}).get("toolCalls") or []
                    out["result"] = {"event": e["type"], "content": d.get("content"), "error": d.get("error")}
            out["files"] = sorted(f for f in os.listdir(s.cwd) if not f.startswith("."))
            out["note"] = open(os.path.join(s.cwd, "note.md")).read()
    finally:
        srv.shutdown()
    print(json.dumps(out, indent=1), flush=True)
    return out


def main():
    page = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=page.serve_forever, daemon=True).start()
    get = f'return await (await fetch("http://127.0.0.1:{page.server_address[1]}/page")).text()'
    two = (f'const r = await Promise.all([fetch("http://127.0.0.1:{page.server_address[1]}/one"), '
           f'fetch("http://127.0.0.1:{page.server_address[1]}/two", {{method: "POST", body: "x"}})]); return r.map((x) => x.status)')
    api = 'const r = await fetch("opencode:///api/info"); return r.status'
    worktree = 'return await tools.opencode.worktree_create({name: "side"})'
    # one attempt per kind of side effect, each caught, so one refusal does not hide the next
    every = "const out = {};\n" + "\n".join(
        f"try {{ out[{name!r}] = String(await ({call})) }} catch (e) {{ out[{name!r}] = 'refused: ' + String(e.message).slice(0, 160) }}"
        for name, call in (
            ("read", 'tools.read({path: "note.md"}).then(() => "read")'),
            ("fetch", f'fetch("http://127.0.0.1:{page.server_address[1]}/page").then((r) => r.status)'),
            ("post", f'fetch("http://127.0.0.1:{page.server_address[1]}/form", {{method: "POST", body: "x"}}).then((r) => r.status)'),
            ("write", 'tools.write({path: "made.md", content: "x"})'),
            ("edit", 'tools.edit({path: "note.md", oldString: "one", newString: "two"})'),
            ("shell", 'tools.shell({command: "touch shelled"})'),
            ("opencode_api", 'fetch("opencode:///api/info").then((r) => r.status)'),
            ("worktree", 'tools.opencode.worktree_create({name: "side"})'),
            ("move", 'tools.opencode.session.move({directory: ".."})'),
        )
    ) + "\nreturn out"
    V = [
        variant("fetch, no session rules", get),
        variant("opencode api, no session rules", api),
        variant("two pages at once, no session rules", two),
        variant("worktree create, no session rules", worktree),
        variant("every side effect, Plan", every, perms=plan()),
    ]
    page.shutdown()
    save("c13-code-mode-web", {"question": "C13: how a page is fetched since 2.7.0, what the asks and rows look like, and what Plan's session rules refuse inside a script",  # noqa: F405
         "opencode_version": version(), "variants": V})


if __name__ == "__main__":
    main()
