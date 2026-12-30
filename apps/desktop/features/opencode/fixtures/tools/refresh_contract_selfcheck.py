"""Self-checks of refresh_contract.py (stdlib only): `python3 -I refresh_contract_selfcheck.py`.

Mini OpenAPI documents stand for the contract: the additions a new OpenCode release makes (a description, a
pattern, an optional property, an enum value, a route, an event, a union member) are not breaking; a removed
field Writer reads, a retyped one, a removed enum value, a newly required request field and a removed event are.
Also: the private server is isolated (HOME and every XDG home inside the work folder), and a flagged change
writes nothing without --accept.
"""
import contextlib, copy, io, json, os, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
WORK = tempfile.mkdtemp(prefix="oc-selfcheck-")  # outside any git checkout: oc.py refuses one inside
os.environ["OC_WORK"] = WORK
import refresh_contract as rc  # noqa: E402

BASE = {
    "openapi": "3.1.0",
    "info": {"title": "t", "version": "0.0.1"},
    "paths": {
        "/api/model": {"get": {
            "parameters": [{"name": "location", "in": "query", "required": False, "schema": {"type": "string"}}],
            "responses": {"200": {"description": "ok", "content": {"application/json": {"schema": {
                "type": "object", "required": ["data"], "properties": {"data": {"type": "array", "items": {"$ref": "#/components/schemas/Model"}}},
            }}}}},
        }},
        "/api/session/{sessionID}/prompt": {"post": {
            "requestBody": {"required": True, "content": {"application/json": {"schema": {
                "type": "object", "required": ["prompt"],
                "properties": {"prompt": {"type": "string"}, "delivery": {"type": "string", "enum": ["steer", "queue"]}},
            }}}},
            "responses": {"200": {"description": "ok"}},
        }},
    },
    "components": {"schemas": {
        "Model": {"type": "object", "required": ["id"], "properties": {
            "id": {"type": "string", "description": "the id"},
            "description": {"type": "string"},  # a PROPERTY named description: a name, not metadata
            "limit": {"type": "object", "properties": {"context": {"type": "integer"}}},
            "type": {"type": "string", "enum": ["chat", "image"]},
        }},
        "Event.A": {"type": "object", "properties": {
            "id": {"type": "string"}, "type": {"enum": ["a.happened"]},
            "data": {"type": "object", "properties": {"n": {"type": "integer"}}, "required": ["n"]},
            "location": {"type": "object", "properties": {"workspaceID": {"type": "string", "pattern": "^wrk"}}},
        }},
        "Event.B": {"type": "object", "properties": {"id": {"type": "string"}, "type": {"enum": ["b.happened"]}, "data": {"type": "object"}}},
    }},
}
USED = {
    "routes": ["GET /api/model", "POST /api/session/{sessionID}/prompt"],
    "events": ["a.happened", "b.happened"],
    "reads": [
        {"route": "GET /api/model", "path": "data[].limit.context", "type": "integer"},
        {"route": "GET /api/model", "path": "data[].id", "type": "string"},
    ],
}


def edit(fn):
    d = copy.deepcopy(BASE)
    fn(d)
    return d


def model(d):
    return d["components"]["schemas"]["Model"]


class Compare(unittest.TestCase):
    def check(self, new):
        return rc.check(BASE, new, USED)

    def test_the_same_document_is_clean(self):
        self.assertEqual(self.check(copy.deepcopy(BASE)), [])

    def test_a_new_release_s_additions_are_not_breaking(self):
        def additions(d):
            m = model(d)
            m["properties"]["id"]["description"] = "reworded"
            m["properties"]["experimental"] = {"type": "object", "required": ["speed"], "properties": {"speed": {"type": "string"}}}
            m["properties"]["type"]["enum"] += ["realtime"]
            m["properties"]["limit"]["properties"]["output"] = {"type": "integer"}
            ev = d["components"]["schemas"]["Event.A"]["properties"]
            ev["location"]["properties"]["workspaceID"]["pattern"] = "^wrk_[A-Za-z0-9_-]+$"
            d["paths"]["/api/new"] = {"get": {"responses": {"200": {"description": "new"}}}}
            d["components"]["schemas"]["Event.C"] = {"type": "object", "properties": {"id": {"type": "string"}, "type": {"enum": ["c.new"]}, "data": {"type": "object"}}}
            body = d["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            body["properties"]["note"] = {"type": "string"}  # an added OPTIONAL body field
            body["properties"]["delivery"]["enum"].append("now")
        self.assertEqual(self.check(edit(additions)), [])

    def test_a_removed_limit_context_is_breaking(self):
        new = edit(lambda d: model(d)["properties"]["limit"]["properties"].pop("context"))
        lines = self.check(new)
        self.assertTrue(any("limit.properties.context: removed" in x or "limit.context" in x for x in lines), lines)
        self.assertTrue(any(x.startswith("read GET /api/model data[].limit.context") for x in lines), lines)

    def test_a_retyped_field_is_breaking(self):
        new = edit(lambda d: model(d)["properties"]["limit"]["properties"]["context"].update(type="string"))
        self.assertTrue(any("type" in x for x in self.check(new)))

    def test_a_removed_enum_value_is_breaking(self):
        new = edit(lambda d: model(d)["properties"]["type"].update(enum=["chat"]))
        self.assertTrue(any("removed ['image']" in x for x in self.check(new)))

    def test_a_newly_required_body_field_is_breaking(self):
        def f(d):
            body = d["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            body["properties"]["note"] = {"type": "string"}
            body["required"].append("note")
        lines = self.check(edit(f))
        self.assertTrue(any("newly required ['note']" in x for x in lines), lines)

    def test_a_newly_required_parameter_and_a_removed_one_are_breaking(self):
        def f(d):
            d["paths"]["/api/model"]["get"]["parameters"].append({"name": "x", "in": "query", "required": True, "schema": {"type": "string"}})
        self.assertTrue(any("newly required" in x for x in self.check(edit(f))))
        g = edit(lambda d: d["paths"]["/api/model"]["get"].update(parameters=[]))
        self.assertTrue(any("removed" in x for x in self.check(g)))

    def test_an_existing_optional_parameter_that_becomes_required_is_breaking(self):
        def f(d):
            d["paths"]["/api/model"]["get"]["parameters"][0]["required"] = True
        lines = self.check(edit(f))
        self.assertTrue(any("parameters[location]" in x and "required" in x for x in lines), lines)

    def test_a_required_parameter_that_becomes_optional_is_fine(self):
        def f(d):
            d["paths"]["/api/model"]["get"]["parameters"][0]["required"] = False
        base = edit(lambda d: d["paths"]["/api/model"]["get"]["parameters"][0].update(required=True))
        self.assertEqual(rc.check(base, edit(f), USED), [])

    def test_a_property_named_description_is_a_name_not_metadata(self):
        new = edit(lambda d: model(d)["properties"].pop("description"))
        self.assertTrue(any("properties.description: removed" in x for x in self.check(new)))

    def test_a_removed_event_is_breaking(self):
        new = edit(lambda d: d["components"]["schemas"].pop("Event.B"))
        self.assertTrue(any("event b.happened: missing" in x for x in self.check(new)))

    def test_a_removed_event_field_is_breaking(self):
        new = edit(lambda d: d["components"]["schemas"]["Event.A"]["properties"]["data"]["properties"].pop("n"))
        self.assertTrue(any(x.startswith("event a.happened") for x in self.check(new)))

    # a response that WIDENS is the break: Writer's types were written for the old, narrower one
    def test_a_response_type_widened_to_a_nullable_list_is_breaking(self):
        new = edit(lambda d: model(d)["properties"]["limit"]["properties"]["context"].update(type=["integer", "null"]))
        self.assertTrue(any("limit" in x and "type" in x for x in self.check(new)), self.check(new))

    def test_a_response_type_widened_to_an_anyof_null_is_breaking(self):
        def f(d):
            ctx = model(d)["properties"]["limit"]["properties"]["context"]
            ctx.pop("type")
            ctx["anyOf"] = [{"type": "integer"}, {"type": "null"}]
        self.assertTrue(any("type" in x for x in self.check(edit(f))), self.check(edit(f)))

    def test_a_response_type_widened_to_two_types_is_breaking(self):
        new = edit(lambda d: model(d)["properties"]["id"].update(type=["string", "integer"]))
        self.assertTrue(any("type" in x for x in self.check(new)), self.check(new))

    def test_a_response_field_that_leaves_required_is_breaking(self):
        new = edit(lambda d: model(d).update(required=[]))
        self.assertTrue(any("no longer required" in x for x in self.check(new)), self.check(new))

    def test_a_request_may_widen_and_a_response_may_narrow(self):
        def f(d):
            body = d["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]["application/json"]["schema"]
            body["properties"]["prompt"]["type"] = ["string", "null"]  # accepts more
            model(d)["properties"]["id"]["type"] = "string"
            model(d)["required"] = ["id", "limit"]  # guarantees more
        self.assertEqual(self.check(edit(f)), [])

    def test_a_nullable_read_is_the_same_as_a_plain_one_for_both_spellings(self):
        def list_form(d):
            model(d)["properties"]["id"]["type"] = ["string", "null"]
        def anyof_form(d):
            model(d)["properties"]["id"] = {"anyOf": [{"type": "string"}, {"type": "null"}]}
        for f in (list_form, anyof_form):
            lines = [x for x in self.check(edit(f)) if x.startswith("read ")]
            self.assertEqual(lines, [], lines)

    def test_a_removed_route_is_breaking(self):
        new = edit(lambda d: d["paths"].pop("/api/model"))
        self.assertTrue(any("missing in the new contract" in x for x in self.check(new)))


class Differences(unittest.TestCase):
    def test_the_reading_list_names_additions_removals_and_changed_values_with_their_place(self):
        old = {"a": 1, "gone": True, "enum": ["x", "y"], "list": [{"k": 1}]}
        new = {"a": 2, "enum": ["x", "z"], "list": [{"k": 1, "came": 3}]}
        self.assertEqual(rc.differences(old, new), [
            ".a: 1 -> 2", '.enum: added ["z"]; removed ["y"]', ".gone: removed", ".list[0].came: added 3"])
        self.assertEqual(rc.differences(old, old), [])


class Pinned(unittest.TestCase):
    """A pinned contract in a folder of its own."""
    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="oc-selfcheck-out-")
        json.dump(BASE, open(os.path.join(self.dir, "openapi.json"), "w"))
        open(os.path.join(self.dir, "VERSION"), "w").write("1.0.0\n")
        self._used = rc.HERE
        used_dir = tempfile.mkdtemp(prefix="oc-selfcheck-used-")
        json.dump(USED, open(os.path.join(used_dir, "used.json"), "w"))
        rc.HERE = used_dir

    def tearDown(self):
        rc.HERE = self._used


class Decide(Pinned):
    def test_a_clean_change_is_written_and_exits_0(self):
        new = copy.deepcopy(BASE)
        model(new)["properties"]["extra"] = {"type": "string"}
        self.assertEqual(rc.decide(new, "1.1.0", self.dir, "", False), 0)
        self.assertEqual(open(os.path.join(self.dir, "VERSION")).read().strip(), "1.1.0")

    def test_a_flagged_change_writes_nothing_without_accept(self):
        new = edit(lambda d: model(d)["properties"]["limit"]["properties"].pop("context"))
        self.assertEqual(rc.decide(new, "2.0.0", self.dir, "", False), 1)
        self.assertEqual(open(os.path.join(self.dir, "VERSION")).read().strip(), "1.0.0")
        self.assertIn("context", json.dumps(json.load(open(os.path.join(self.dir, "openapi.json")))))
        self.assertEqual(rc.decide(new, "2.0.0", self.dir, "", True), 0)
        self.assertEqual(open(os.path.join(self.dir, "VERSION")).read().strip(), "2.0.0")


class Published(Pinned):
    """`--published`: a look ahead. The network is stubbed."""
    def ask(self, doc, *more):
        asked, real, pinned = [], rc.published, rc.PINNED
        rc.published, rc.PINNED = (lambda v: asked.append(v) or doc), os.path.join(self.dir, "openapi.json")
        before = {f: open(os.path.join(self.dir, f)).read() for f in os.listdir(self.dir)}
        out = io.StringIO()
        try:
            with contextlib.redirect_stdout(out):
                code = rc.main(["--published", "1.1.0", *more])
        finally:
            rc.published, rc.PINNED = real, pinned
        self.assertEqual(asked, ["1.1.0"])
        self.assertEqual({f: open(os.path.join(self.dir, f)).read() for f in os.listdir(self.dir)}, before, "nothing is written")
        return code, out.getvalue()

    def test_it_reports_against_the_pinned_contract_and_writes_nothing(self):
        new = edit(lambda d: model(d)["properties"].update(extra={"type": "string"}))
        code, out = self.ask(new)
        self.assertEqual(code, 0)
        self.assertIn("changed route GET /api/model", out)
        self.assertIn("nothing written", out)

    def test_a_breaking_line_is_exit_1_and_an_out_folder_is_not_written_either(self):
        new = edit(lambda d: model(d)["properties"]["limit"]["properties"].pop("context"))
        to = os.path.join(self.dir, "scratch")
        code, out = self.ask(new, "--out", to, "--accept")
        self.assertEqual(code, 1)
        self.assertIn("BREAKING", out)
        self.assertFalse(os.path.exists(to))

    def test_only_a_release_number_is_asked_for(self):
        for bad in ("latest", "2.7", "v2.7.0", "2.7.0/../../x"):
            with self.assertRaises(SystemExit):
                rc.published(bad)

    def test_a_missing_previous_is_an_error(self):
        self.assertEqual(self.ask(copy.deepcopy(BASE), "--previous", os.path.join(self.dir, "nope.json"))[0], 2)


class Version(unittest.TestCase):
    """`gc_helpers.version()` never gives an empty version. No program is started."""
    def test_a_program_that_fails_or_says_nothing_is_an_error(self):
        import gc_helpers as g
        real = g.subprocess.run
        try:
            for code, said, ok in ((0, "2.7.0\n", True), (1, "2.7.0\n", False), (0, " \n", False)):
                g.subprocess.run = lambda *a, **k: g.subprocess.CompletedProcess(a, code, said, "why")
                if ok:
                    self.assertEqual(g.version(), "2.7.0")
                else:
                    self.assertRaises(RuntimeError, g.version)
        finally:
            g.subprocess.run = real


class Previous(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="oc-selfcheck-out-")
        used_dir = tempfile.mkdtemp(prefix="oc-selfcheck-used-")
        json.dump(USED, open(os.path.join(used_dir, "used.json"), "w"))
        self._here = rc.HERE
        rc.HERE = used_dir

    def tearDown(self):
        rc.HERE = self._here

    def written(self):
        return os.path.exists(os.path.join(self.dir, "openapi.json"))

    def test_an_explicit_previous_that_is_missing_is_an_error(self):
        self.assertEqual(rc.decide(copy.deepcopy(BASE), "1.0.0", self.dir, os.path.join(self.dir, "nope.json"), False), 2)
        self.assertFalse(self.written())

    def test_a_missing_default_previous_needs_first(self):
        self.assertEqual(rc.decide(copy.deepcopy(BASE), "1.0.0", self.dir, "", False), 2)
        self.assertFalse(self.written())
        self.assertEqual(rc.decide(copy.deepcopy(BASE), "1.0.0", self.dir, "", False, first=True), 0)
        self.assertTrue(self.written())

    def test_the_reads_are_checked_even_with_no_previous(self):
        new = edit(lambda d: model(d)["properties"]["limit"]["properties"].pop("context"))
        self.assertEqual(rc.decide(new, "1.0.0", self.dir, "", False, first=True), 1)
        self.assertFalse(self.written())


class Isolation(unittest.TestCase):
    def test_the_private_server_s_homes_are_inside_the_work_folder(self):
        from oc import Server
        s = Server("selfcheck", cfg={}, global_config={})
        rc.assert_isolated(s, WORK)
        env = s.build_env()
        self.assertTrue(os.path.abspath(env["HOME"]).startswith(os.path.abspath(WORK) + os.sep), env["HOME"])
        # the check fails for a server that keeps the real home
        real = Server("selfcheck-real", cfg={})
        with self.assertRaises(RuntimeError):
            rc.assert_isolated(real, WORK)


if __name__ == "__main__":
    unittest.main()
