"""C12 (2026-12-18, review of the 2.5.1 move): 2.5.1 adds the policy actions `experimental.tool.auto`,
`experimental.permission.save` and `experimental.server.pair`. The user's global config loads by design, and Writer's guard only
looks at `mcp.use`. Does a GLOBAL policy of either of the first two take Writer's cards away?

Per variant, the same setup as s47: a SYNTHETIC global config (HOME and the XDG homes in the work folder), the provider on the
local fake model, Writer's config shape (`*: ask`), one `write` call by the fake model, every ask answered with the variant's reply.
Recorded: whether `permission.asked` arrived (action, save), how the turn ended, whether the file exists, and the saved rules that
appeared in `GET /api/permission/saved` (before the run's own cleanup). No model, login or real file is involved.

Results: `global-c12-policy-actions.json` (scrubbed by `gc_helpers.save`). Nothing here changes Writer."""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gc_helpers import *  # noqa: F403


def P(action, resource, effect):
    return {"action": action, "resource": resource, "effect": effect}


def variant(label, policies, reply):
    target = os.path.join(os.path.realpath(WORK), "cwd-c12", "made.txt")  # noqa: F405  (the session's own directory)
    srv, port, rec = fake("c12", call="write", args={"path": target, "content": "x\n"}, reply="done")  # noqa: F405
    glob = {"providers": {"fake-a": provider(port)}, "policies": policies}  # noqa: F405
    out = {"variant": label, "global_policies": policies, "reply": reply}
    try:
        with Server("c12", cfg=writer_cfg(), global_config=glob) as s:  # noqa: F405
            time.sleep(1)
            sid = s.session(model="fake-model", provider="fake-a", agent="writer", perms=[])
            n = len(s.events)
            s.prompt(sid, "Go.")
            asks = []

            def decide(e):
                d = e["data"]
                asks.append({"action": d.get("action"), "resources": d.get("resources"), "save": d.get("save")})
                return reply

            end = s.drive(sid, decide, timeout=45, start=n)
            time.sleep(1)
            code, saved = s.api("GET", "/api/permission/saved", timeout=10)
            out["asks"] = asks
            out["turn"] = end["type"] if end else "timeout"
            out["file_written"] = os.path.exists(target)
            out["saved_rules"] = [{"action": r.get("action"), "resource": r.get("resource")} for r in (saved or {}).get("data", [])] if code == 200 else code
    finally:
        srv.shutdown()
    print(label, "->", json.dumps({k: out[k] for k in ("asks", "turn", "file_written", "saved_rules")}), flush=True)
    return out


def main():
    version = os.popen(f"{os.environ.get('OC_BIN') or 'opencode'} --version").read().strip()
    auto = P("experimental.tool.auto", "*", "allow")
    save_ = P("experimental.permission.save", "*", "allow")
    R = {"question": "C12: does a global policy of experimental.tool.auto or experimental.permission.save take Writer's cards away or save a rule Writer did not write?",
         "opencode_version": version, "variants": [
             variant("baseline, reply once", [], "once"),
             variant("baseline, reply always", [], "always"),
             variant("tool.auto allow, reply once", [auto], "once"),
             variant("permission.save allow, reply once", [save_], "once"),
             variant("permission.save deny, reply always", [P("experimental.permission.save", "*", "deny")], "always"),
         ]}
    save("c12-policy-actions", R)  # noqa: F405


if __name__ == "__main__":
    main()
