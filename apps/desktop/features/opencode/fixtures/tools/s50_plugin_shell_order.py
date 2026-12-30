"""C14 (2026-12-30, the 2.7.0 move): does a plugin's `tool.hook("execute.before")` still run before the `shell` permission
ask, may it rewrite and refuse a command, and does it see the shell calls of a Code Mode script? Writer's shell gate rests on
all four (ADR 2026-12-02; first probed by hand on 2.4.3, `../plugin-shell-order-probe.json`).

A throwaway plugin in the synthetic global config logs each hook call and rewrites `echo original` / refuses `echo refused`;
the fake model scripts one call. The reply to the ask is held until the log was read. No model, login or real file.

  OC_WORK=<scratch> OC_FIXTURES=.. python3 -I s50_plugin_shell_order.py

Result: `global-c14-plugin-shell-order.json`. Re-run it on every OpenCode upgrade: the contract does not show the plugin API."""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gc_helpers import *  # noqa: F403

PLUGIN = r'''
import { appendFileSync } from "node:fs"
export default {
  id: "c14-plug",
  setup: async (ctx) => {
    await ctx.tool.hook("execute.before", async (event) => {
      appendFileSync(process.env.C14_MARKER, JSON.stringify({ tool: event.tool, input: event.input, id: event.id }) + "\n")
      if (event.input?.command === "echo refused") throw new Error("refused by the plugin")
      if (event.input?.command === "echo original") event.input.command = "echo rewritten"
    })
  },
}
'''


def variant(label, call, args):
    marker = os.path.join(WORK, "c14.mark")  # noqa: F405
    if os.path.exists(marker):
        os.remove(marker)
    log = lambda: [json.loads(x) for x in open(marker).read().splitlines()] if os.path.exists(marker) else []
    srv, port, rec = fake("c14", call=call, args=args, reply="done")  # noqa: F405
    out = {"variant": label, "asks": []}
    try:
        with Server("c14", cfg=writer_cfg(), global_config={"providers": {"fake-a": provider(port)}},  # noqa: F405
                    global_files={"plugins/plug.js": PLUGIN}, env={"C14_MARKER": marker}) as s:
            time.sleep(4)
            sid = s.session(model="fake-model", provider="fake-a", agent="writer", perms=[])
            n = len(s.events)
            s.prompt(sid, "Go.")

            def decide(e):
                d = e["data"]
                if d["action"] == "execute":
                    return "once"
                seen = [x for x in log() if x["tool"] == "shell"]
                out["asks"].append({"action": d["action"], "resources": d.get("resources"), "hook_ran_before_the_ask": bool(seen),
                                    "source_is_the_hooks_call": bool(seen) and (d.get("source") or {}).get("id") == seen[-1]["id"]})
                return "once"

            end = s.drive(sid, decide, timeout=45, start=n)
            out["hook_calls"] = [{"tool": x["tool"], "input": x["input"]} for x in log()]
            out["turn"] = end["type"] if end else "timeout"
            out["result"] = next(({"event": e["type"], "content": e["data"].get("content"), "error": e["data"].get("error")} for e in s.events[n:]
                                  if e["type"] in ("session.tool.success", "session.tool.failed") and e["data"].get("sessionID") == sid), None)
    finally:
        srv.shutdown()
    print(json.dumps(out), flush=True)
    return out


if __name__ == "__main__":
    script = lambda c: {"code": f"return await tools.shell({{command: {json.dumps(c)}}})"}
    V = [
        variant("a direct call the plugin rewrites", "shell", {"command": "echo original", "description": "x"}),
        variant("a direct call the plugin refuses", "shell", {"command": "echo refused", "description": "x"}),
        variant("the same rewrite inside a script", "execute", script("echo original")),
        variant("the same refusal inside a script", "execute", script("echo refused")),
    ]
    save("c14-plugin-shell-order", {"question": "C14: the plugin's execute.before hook and the shell permission ask", "opencode_version": version(), "variants": V})  # noqa: F405
