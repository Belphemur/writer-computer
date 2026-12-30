"""Refresh the pinned OpenAPI contract from a private OpenCode server and gate the upgrade (stdlib only).

  python3 -I refresh_contract.py --out DIR [--bin opencode] [--previous FILE] [--first] [--work DIR] [--accept]
                                   [--published X.Y.Z]

Run from this folder, DIR is `../../contract`. --previous defaults to DIR/openapi.json; an explicit --previous
that does not exist, or a missing default without --first (the very first pin), is an error (exit 2).
--work holds the private server's config, home and logs (default: a fresh temporary directory, never inside a
git checkout).

--published X.Y.Z reads the document OpenCode publishes with that tag instead of starting a server: for looking
ahead when the installed OpenCode is older. Same routes, events and shapes, other names for some schemas.

Starts its own server (same safety rules as run.py: a free port, a synthetic HOME and XDG_* homes inside the
work folder, no model call), reads `GET /api/info` for the version and `GET /openapi.json`, and compares the new
document with the previous one BEFORE writing anything:

  - what Writer uses (used.json, generated from `rust/opencode_api.rs`: its routes, events and the response
    fields it reads through `Value`) is compared semantically: a removed property, a changed type, a removed
    enum value, a removed response or union member, a newly required request field, or a read path that no
    longer resolves with its type is a breaking change; a description, a pattern, an added optional property or
    an added enum value is not;
  - a response that WIDENS (a type gains a type or null, a field leaves `required`) is breaking: Writer's types were
    written for the narrower one; a request may widen and a response may narrow freely;
  - on a breaking change nothing is written and the exit code is 1, unless --accept says a person read the
    report and takes the new contract (fix the wire types after that; the Rust contract test is the next gate).

On success it writes DIR/openapi.json (the document, stamped with `info["x-opencode-version"]`) and DIR/VERSION
(the version alone: the one place Writer's minimum supported OpenCode comes from, `MIN_VERSION`).

Self-checks: `python3 -I refresh_contract_selfcheck.py`.
"""
import argparse, json, os, re, sys, tempfile, urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

HERE = os.path.dirname(os.path.abspath(__file__))
# Keys of a schema node that say nothing about its shape. They are dropped from schema nodes only: a
# PROPERTY named "description" or "title" is a name in a `properties` map and stays.
METADATA = ("description", "title", "examples", "example", "$comment")
NAME_MAPS = ("properties", "patternProperties", "$defs", "definitions", "dependentSchemas")


def resolve(node, schemas, depth=0, seen=(), names=False):
    """The node with every $ref followed. `names`: the node is a map of names (a `properties` object), whose
    keys are kept whatever they are."""
    if isinstance(node, dict):
        if not names and "$ref" in node:
            name = node["$ref"].split("/")[-1]
            if name in seen or depth > 12:
                return "<" + name + ">"
            return resolve(schemas.get(name, {}), schemas, depth + 1, seen + (name,))
        return {
            k: resolve(v, schemas, depth, seen, names=(not names and k in NAME_MAPS))
            for k, v in node.items()
            if names or k not in METADATA
        }
    if isinstance(node, list):
        return [resolve(x, schemas, depth, seen) for x in node]
    return node


def routes(doc):
    out = {}
    schemas = doc.get("components", {}).get("schemas", {})
    for path, ops in doc.get("paths", {}).items():
        for method, op in ops.items():
            if isinstance(op, dict):
                out[f"{method.upper()} {path}"] = resolve({k: op.get(k) for k in ("parameters", "requestBody", "responses")}, schemas)
    return out


def events(doc):
    schemas = doc.get("components", {}).get("schemas", {})
    out = {}
    for name, sch in schemas.items():
        props = sch.get("properties", {}) if isinstance(sch, dict) else {}
        t = props.get("type", {}).get("enum") if isinstance(props.get("type"), dict) else None
        if t and len(t) == 1 and "data" in props and ("id" in props or "created" in props):
            out[t[0]] = resolve(sch, schemas)
    return out


# ------------------------------------------------------------------------------------------------
# The semantic comparison: what in `new` can break a client written against `old`.

UNIONS = ("anyOf", "oneOf", "allOf")


def types_of(node):
    """The JSON types a node allows: its own `type`, else the types its union members allow (a schema
    that moved its `type` into an `allOf` is the same schema)."""
    if not isinstance(node, dict):
        return set()
    t = node.get("type")
    if t:
        return set(t) if isinstance(t, list) else {t}
    out = set()
    for key in UNIONS:
        for m in node.get(key, []) if isinstance(node.get(key), list) else []:
            out |= types_of(m)
    return out


def discriminator(member):
    """The single value of a member's `type` property (an event's name), when it has one."""
    t = member.get("properties", {}).get("type", {}) if isinstance(member, dict) else {}
    e = t.get("enum") if isinstance(t, dict) else None
    return e[0] if e and len(e) == 1 else None


def breaking(old, new, direction, path="", out=None):
    """Breaking changes from `old` to `new` as strings. `direction` is "request" (what Writer sends: a newly
    required field breaks it) or "response" (what Writer receives: a removed field breaks it)."""
    out = [] if out is None else out
    if isinstance(old, dict) and isinstance(new, dict):
        _dict(old, new, direction, path, out)
    elif isinstance(old, list) and isinstance(new, list):
        pass  # lists are handled by the keys that own them (required, enum, unions, parameters)
    elif isinstance(old, bool) and isinstance(new, bool):
        if direction == "request" and path.endswith("requestBody.required") and new and not old:
            out.append(f"{path}: the body is now required")
    elif type(old) is not type(new) and not (old is None or new is None):
        out.append(f"{path or '<root>'}: {type(old).__name__} -> {type(new).__name__}")
    return out


def _dict(old, new, direction, path, out):
    # types
    # `"null"` in a type list is an `anyOf` null branch: types_of sees both the same way. What Writer
    # sends may only widen, what it receives may only narrow.
    a, b = types_of(old), types_of(new)
    if direction == "request" and a and not a <= b:
        out.append(f"{path}.type: {sorted(a)} -> {sorted(b)} (narrowed)")
    elif direction == "response" and a and not b <= a:
        out.append(f"{path}.type: {sorted(a)} -> {sorted(b)} (widened)")
    if "const" in old and old["const"] != new.get("const", old["const"]):
        out.append(f"{path}.const: {old['const']!r} -> {new['const']!r}")
    # enum: a removed value
    if isinstance(old.get("enum"), list) and isinstance(new.get("enum"), list):
        gone = [v for v in old["enum"] if v not in new["enum"]]
        if gone:
            out.append(f"{path}.enum: removed {gone}")
    elif isinstance(old.get("enum"), list) and "enum" not in new and "const" not in new:
        pass  # an enum widened to its type
    # properties: a removed one; the rest recursed (a property is the same as before or better)
    op, np_ = old.get("properties"), new.get("properties")
    if isinstance(op, dict):
        for name, sub in op.items():
            if not isinstance(np_, dict) or name not in np_:
                out.append(f"{path}.properties.{name}: removed")
            else:
                breaking(sub, np_[name], direction, f"{path}.{name}", out)
    # required: a newly required field breaks what Writer sends; a field that leaves it breaks what
    # Writer receives (it may now be absent)
    if direction == "response" and isinstance(old.get("required"), list) and isinstance(new.get("required", []), list):
        gone = [r for r in old["required"] if r not in new.get("required", []) and r in (new.get("properties") or {})]
        if gone:
            out.append(f"{path}.required: {gone} no longer required")
    if direction == "request" and isinstance(old.get("required", []), list) and isinstance(new.get("required", []), list):
        added = [r for r in new.get("required", []) if r not in old.get("required", [])]
        if added:
            out.append(f"{path}.required: newly required {added}")
    for key in ("items", "additionalProperties"):
        if key in old:
            o, n = old[key], new.get(key)
            if isinstance(o, dict) and isinstance(n, dict):
                breaking(o, n, direction, f"{path}.{key}", out)
            elif o is not False and n is False:
                out.append(f"{path}.{key}: now refused")
            elif isinstance(o, dict) and n is None:
                out.append(f"{path}.{key}: removed")
    if isinstance(old.get("prefixItems"), list) and isinstance(new.get("prefixItems"), list):
        for i, (o, n) in enumerate(zip(old["prefixItems"], new["prefixItems"])):
            breaking(o, n, direction, f"{path}.prefixItems[{i}]", out)
    # unions: every old member must still have a compatible new member (matched by its discriminator when
    # it has one: an event inserted in the middle shifts every index)
    for key in UNIONS:
        if isinstance(old.get(key), list) and isinstance(new.get(key), list):
            _union(old[key], new[key], direction, f"{path}.{key}", out)
    # parameters: by name and place
    if isinstance(old.get("parameters"), list) and isinstance(new.get("parameters"), list):
        index = {(p.get("name"), p.get("in")): p for p in new["parameters"] if isinstance(p, dict)}
        for p in old["parameters"]:
            k = (p.get("name"), p.get("in"))
            label = f"{path}.parameters[{k[0]}]"
            if k not in index:
                out.append(f"{label}: removed")
                continue
            breaking(p, index[k], direction, label, out)
            if p.get("required") is not True and index[k].get("required") is True:
                out.append(f"{label}: now required")
        old_keys = {(p.get("name"), p.get("in")) for p in old["parameters"]}
        for k, p in index.items():
            if k not in old_keys and p.get("required"):
                out.append(f"{path}.parameters[{k[0]}]: newly required")
    # requestBody / responses / content: a removed key is a removed reply or media type
    for key in ("requestBody", "responses", "content", "schema"):
        if key in old:
            if key not in new:
                out.append(f"{path}.{key}: removed")
            elif key in ("responses", "content") and isinstance(old[key], dict) and isinstance(new[key], dict):
                for name, sub in old[key].items():
                    if name not in new[key]:
                        out.append(f"{path}.{key}.{name}: removed")
                    else:
                        d = "response" if key == "responses" or direction == "response" else direction
                        breaking(sub, new[key][name], d, f"{path}.{key}.{name}", out)
            else:
                d = "request" if key == "requestBody" else direction
                breaking(old[key], new[key], d, f"{path}.{key}", out)
    # a request body that became required
    if path.endswith("requestBody") and new.get("required") is True and old.get("required") is not True and direction == "request":
        out.append(f"{path}.required: the body is now required")


def _union(old_members, new_members, direction, path, out):
    by_key = {}
    for m in new_members:
        k = discriminator(m)
        if k is not None:
            by_key.setdefault(k, []).append(m)
    for i, o in enumerate(old_members):
        k = discriminator(o)
        pool = by_key.get(k, []) if k is not None else new_members
        if not any(not breaking(o, n, direction, "") for n in pool):
            # the first candidate's reasons say what went wrong
            why = breaking(o, pool[0], direction, "")[:2] if pool else ["no such member"]
            out.append(f"{path}[{k if k is not None else i}]: no compatible member now ({'; '.join(why)})")


def read_types(doc, route, path):
    """The `type`s a response path resolves to in `doc` (empty: it does not resolve). Path syntax as in
    `opencode_api.rs` `READS`: `.` between properties, `[]` an array's items, `*` a map's values."""
    method, template = route.split(" ", 1)
    schemas = doc.get("components", {}).get("schemas", {})
    try:
        reply = doc["paths"][template][method.lower()]["responses"]["200"]["content"]["application/json"]["schema"]
    except KeyError:
        return []
    tokens = []
    for seg in path.split("."):
        name = seg.split("[", 1)[0]
        if name:
            tokens.append(name)
        tokens += ["[]"] * seg.count("[]")
    nodes = [reply]
    for t in tokens:
        nxt = []
        for n in nodes:
            for b in _branches(n, schemas):
                if t == "[]":
                    if "items" in b:
                        nxt.append(b["items"])
                elif t == "*":
                    if isinstance(b.get("additionalProperties"), dict):
                        nxt.append(b["additionalProperties"])
                elif t in b.get("properties", {}):
                    nxt.append(b["properties"][t])
        nodes = nxt
    out = []
    for n in nodes:
        for b in _branches(n, schemas):
            t = types_of(b) - {"null"}
            if t:
                out.append(t)
    return out


def _branches(node, schemas, depth=0):
    if depth > 12 or not isinstance(node, dict):
        return []
    if "$ref" in node:
        return _branches(schemas.get(node["$ref"].split("/")[-1], {}), schemas, depth + 1)
    members = [m for k in UNIONS for m in node.get(k, [])]
    if not members:
        return [node]
    return [b for m in members for b in _branches(m, schemas, depth + 1)]


def check(prev, new, used):
    """Every breaking change Writer would feel, as report lines (empty: safe to take the new contract)."""
    lines = []
    ro, rn = routes(prev), routes(new)
    for key in sorted(used.get("routes", [])):
        if key not in rn:
            lines.append(f"route {key}: missing in the new contract")
        elif key in ro:
            # parameters and requestBody are what Writer sends, responses what it receives
            for x in breaking(ro[key], rn[key], "request"):
                lines.append(f"route {key}: {x}")
    eo, en = events(prev), events(new)
    for key in sorted(used.get("events", [])):
        if key not in en:
            lines.append(f"event {key}: missing in the new contract")
        elif key in eo:
            for x in breaking(eo[key], en[key], "response", "event"):
                lines.append(f"event {key}: {x}")
    return lines + check_reads(new, used)


def check_reads(new, used):
    """The response paths Writer reads through `Value` (used.json "reads"), against the new document alone: each
    must resolve, to the type Writer expects (`a|b`: either). A null branch is no type: the code reads through
    `as_str` and friends, which take null for absent."""
    lines = []
    for r in used.get("reads", []):
        have = read_types(new, r["route"], r["path"])
        allowed = set(r["type"].split("|"))
        if not have:
            lines.append(f"read {r['route']} {r['path']}: no longer in the contract")
        elif any(not (t <= allowed) for t in have):
            lines.append(f"read {r['route']} {r['path']}: now {[sorted(t) for t in have]}, Writer expects {r['type']}")
    return lines


def differences(old, new, path="", out=None):
    """Every difference between two resolved nodes as lines, breaking or not: the reading list of an upgrade."""
    out = [] if out is None else out
    if isinstance(old, dict) and isinstance(new, dict):
        for k in sorted(set(old) | set(new)):
            if k not in new:
                out.append(f"{path}.{k}: removed")
            elif k not in old:
                out.append(f"{path}.{k}: added {json.dumps(new[k])[:120]}")
            else:
                differences(old[k], new[k], f"{path}.{k}", out)
    elif isinstance(old, list) and isinstance(new, list) and len(old) == len(new) and any(isinstance(x, (dict, list)) for x in old):
        for i, (o, n) in enumerate(zip(old, new)):
            differences(o, n, f"{path}[{i}]", out)
    elif isinstance(old, list) and isinstance(new, list) and old != new:
        gone, came = [x for x in old if x not in new], [x for x in new if x not in old]
        out.append(f"{path}: added {json.dumps(came)[:160]}; removed {json.dumps(gone)[:160]}")
    elif old != new:
        out.append(f"{path}: {json.dumps(old)[:80]} -> {json.dumps(new)[:80]}")
    return out


def report(prev, new, used):
    """Prints what changed: added and removed routes and events, every difference inside what Writer uses
    (information), and the breaking lines."""
    ro, rn = routes(prev), routes(new)
    eo, en = events(prev), events(new)
    print(f"routes: {len(rn)} now, {len(ro)} before; added {sorted(set(rn) - set(ro))}; removed {sorted(set(ro) - set(rn))}")
    print(f"events: {len(en)} now, {len(eo)} before; added {sorted(set(en) - set(eo))}; removed {sorted(set(eo) - set(en))}")
    for kind, old_map, new_map in (("route", ro, rn), ("event", eo, en)):
        for key in sorted(used.get(kind + "s", [])):
            for x in differences(old_map.get(key, {}), new_map.get(key, {})):
                print(f"  changed {kind} {key}: {x}")
    lines = check(prev, new, used)
    for line in lines:
        print("  BREAKING", line)
    return lines


def assert_isolated(server, work):
    """The private server's HOME and every XDG home are inside the work folder: nothing of the user's own
    OpenCode setup, login or data can be read."""
    env = server.build_env()
    work = os.path.abspath(work)
    for key in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"):
        v = os.path.abspath(env.get(key, ""))
        if os.path.commonpath([v, work]) != work:
            raise RuntimeError(f"{key} is outside the work folder: refusing to start")


PUBLISHED = "https://raw.githubusercontent.com/anomalyco/opencode/v{}/packages/protocol/openapi.json"


PINNED = os.path.normpath(os.path.join(HERE, "..", "..", "contract", "openapi.json"))


def published(version):
    """The document published with a release's tag, or an error that says what is wrong with the version or the tag."""
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"--published takes a release as X.Y.Z, not {version!r}")
    request = urllib.request.Request(PUBLISHED.format(version), headers={"User-Agent": "release-check"})
    with urllib.request.urlopen(request, timeout=60) as reply:
        return json.load(reply)


def served(work):
    """The version and the document of a private server of the installed OpenCode."""
    from oc import Server
    # global_config={}: HOME and the XDG data, cache and state homes move into the work folder too
    server = Server("contract", cfg={}, global_config={})
    assert_isolated(server, work)
    with server as s:
        code, info = s.api("GET", "/api/info")
        code, doc = s.api("GET", "/openapi.json")
        assert code == 200 and "openapi" in doc, code
    return info["version"], doc


def main(argv=None):
    p = argparse.ArgumentParser()
    p.add_argument("--out", default="", help="the contract folder to write (required, but for --published)")
    p.add_argument("--bin", default=None)
    p.add_argument("--previous", default="", help="the old openapi.json (default: OUT/openapi.json when it exists)")
    p.add_argument("--work", default="", help="folder for the private server's config, home and logs (default: a temp dir)")
    p.add_argument("--accept", action="store_true", help="write the new contract although Writer-used parts changed")
    p.add_argument("--first", action="store_true", help="there is no previous contract (the very first pin): nothing to compare, the reads are still checked")
    p.add_argument("--published", default="", metavar="X.Y.Z", help="look ahead: report what the document published with this tag changes against the pinned contract (or --previous); starts nothing and writes nothing")
    a = p.parse_args(argv)
    if a.published:
        return preview(published(a.published), a.previous or PINNED)
    if not a.out:
        p.error("--out is required")
    work = os.path.abspath(a.work) if a.work else tempfile.mkdtemp(prefix="oc-contract-")
    os.environ["OC_WORK"] = work  # before oc is imported: it reads its folders at import time
    if a.bin:
        os.environ["OC_BIN"] = a.bin
    version, doc = served(work)
    doc.setdefault("info", {})["x-opencode-version"] = version  # the API reports "0.0.1": the stamp says which release this is
    return decide(doc, version, a.out, a.previous, a.accept, a.first)


def used_list():
    with open(os.path.join(HERE, "used.json")) as f:
        return json.load(f)


def preview(doc, prev_path):
    """The report alone, nothing written. Returns 0, 1 with a breaking line, 2 when there is nothing to compare with."""
    if not os.path.exists(prev_path):
        print(f"--previous {prev_path}: no such file")
        return 2
    with open(prev_path) as f:
        flagged = report(json.load(f), doc, used_list())
    print("report only: nothing written")
    return 1 if flagged else 0


def decide(doc, version, out_dir, previous, accept, first=False):
    """Compare, then write (or not). Returns the exit code: 0 written, 1 breaking (nothing written), 2 usage."""
    default = os.path.join(out_dir, "openapi.json")
    prev_path = previous or default
    used = used_list()
    if os.path.exists(prev_path):
        prev = json.load(open(prev_path))  # read first: it may be the file that is written below
        flagged = report(prev, doc, used)
    elif previous:
        print(f"--previous {previous}: no such file")
        return 2
    elif first:
        print("no previous contract (--first): only the reads are checked")
        flagged = check_reads(doc, used)
        for line in flagged:
            print("  BREAKING", line)
    else:
        print(f"no previous contract at {default}: pass --previous FILE, or --first for the very first pin")
        return 2
    if flagged and not accept:
        print(f"Writer-used contract changed ({len(flagged)}): nothing written; read the report, then --accept")
        return 1
    os.makedirs(out_dir, exist_ok=True)
    json.dump(doc, open(os.path.join(out_dir, "openapi.json"), "w"), indent=1, sort_keys=False)
    open(os.path.join(out_dir, "VERSION"), "w").write(version + "\n")
    print("wrote openapi.json and VERSION for OpenCode", version)
    print("Writer-used contract changed (accepted)" if flagged else "Nothing Writer uses changed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
