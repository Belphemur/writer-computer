#!/usr/bin/env python3
"""Deterministic tests for state.py (stdlib unittest, no network, no clock)."""
from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("state", HERE / "state.py")
state = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(state)

FIXTURE = """# Server mode — implementation state

Last updated: 2026-12-24 16:49 EST (check `date` — edit this line whenever you touch the file).

Preamble text.

## Where things live

- somewhere

## Phase board

Legend: `pending` -> `implementing` -> `in review` -> `fixing` -> `done`.

| # | Phase (issue #117) | Status | Job | Head | Blind review verdict |
|---|---|---|---|---|---|
| 1 | Host port | **done** — `LAND` `0/0/0/5/2` | `p1` | `d644423a` | LAND |
| 2 | `writer serve` | **done** — `LAND` | `p2` | `ff3d0a06` | LAND |
| 3 | Chat ownership | **done** — `LAND` | `p3` | `dabdfc51` | LAND |
| 4 | Control channel | **done** — `LAND` | `p4` | `b637e5b9` | LAND |
| 5 | Desktop `features/server` | **fixing** — fix 5 running | `-p5-fix5` (running) | `e2ff951d` (pushed) · local `46003aef` | review 5: NO-LAND (0/1/3/3/0) |
| 6 | Phase-0 `matrix-sdk` spike | pending | — | — | — |
| 7 | `gateway` feature | pending | — | — | — |
| 8 | Desktop live follow | pending | — | — | — |

## Verified so far

- first bullet
- second bullet with a `|` pipe in code `a\\|b`

## Next action

1. Finish fix 5
2. Then review 6
"""


class ParseTests(unittest.TestCase):
    def test_parse_rows_and_updated(self):
        got = state.parse(FIXTURE)
        self.assertEqual(got["updated"], "2026-12-24 16:49 EST")
        self.assertEqual([r["number"] for r in got["rows"]], [1, 2, 3, 4, 5, 6, 7, 8])
        r5 = next(r for r in got["rows"] if r["number"] == 5)
        self.assertEqual(r5["status_tag"], "fixing")
        self.assertIn("local `46003aef`", r5["head"])
        self.assertEqual(r5["verdict"], "review 5: NO-LAND (0/1/3/3/0)")
        self.assertEqual(got["verified_bullets"], 2)
        self.assertEqual(got["next_action_lines"], 2)

    def test_status_tag_variants(self):
        self.assertEqual(state.status_tag("**done** — stuff"), "done")
        self.assertEqual(state.status_tag("pending"), "pending")
        self.assertEqual(state.status_tag("**in review** x"), "in review")
        self.assertEqual(state.status_tag("fixed-up"), "fixed-up")

    def test_split_escaped_pipe(self):
        cells = state._split_row("| 1 | a \\| b | c |")
        self.assertEqual(cells, [" 1 ", " a \\| b ", " c "])

    def test_check_ok_on_fixture(self):
        self.assertEqual(state.check(FIXTURE), [])


class EditTests(unittest.TestCase):
    def test_set_updated(self):
        out = state.set_updated(FIXTURE, "2026-12-24 17:00 EST")
        self.assertIn("Last updated: 2026-12-24 17:00 EST (check `date`", out)
        self.assertEqual(state.parse(out)["updated"], "2026-12-24 17:00 EST")
        self.assertEqual(state.check(out), [])
        # exactly one line changed
        a, b = FIXTURE.split("\n"), out.split("\n")
        self.assertEqual(sum(1 for x, y in zip(a, b) if x != y), 1)

    def test_set_updated_requires_stamp(self):
        with self.assertRaises(state.StateError):
            state.set_updated(FIXTURE, "  ")
        with self.assertRaises(state.StateError):
            state.set_updated(FIXTURE, "two\nlines")

    def test_set_row_roundtrip(self):
        out = state.set_row(FIXTURE, 5, status="**done** — LAND 0/0/0/0/0", head="`abc12345` (pushed)")
        r5 = next(r for r in state.parse(out)["rows"] if r["number"] == 5)
        self.assertEqual(r5["status_tag"], "done")
        self.assertEqual(r5["head"], "`abc12345` (pushed)")
        self.assertEqual(r5["job"], "`-p5-fix5` (running)")  # untouched cell preserved
        self.assertEqual(state.check(out), [])
        a, b = FIXTURE.split("\n"), out.split("\n")
        self.assertEqual(sum(1 for x, y in zip(a, b) if x != y), 1)

    def test_set_row_pipes_are_escaped(self):
        out = state.set_row(FIXTURE, 6, verdict="a | b")
        r6 = next(r for r in state.parse(out)["rows"] if r["number"] == 6)
        self.assertEqual(r6["verdict"], "a | b")
        self.assertEqual(state.check(out), [])

    def test_set_row_refuses_bad_status_and_missing_row(self):
        with self.assertRaises(state.StateError):
            state.set_row(FIXTURE, 6, status="bogus")
        with self.assertRaises(state.StateError):
            state.set_row(FIXTURE, 99, status="done")

    def test_add_row_appends_after_the_last_row_and_is_idempotent(self):
        out = state.add_row(FIXTURE, 9, "Owner issue #120 fix round", status="**fixing** — running",
                            job="`-issue120` (running)", head="`384a9d23` (pushed)", verdict="issue #120: 47 findings")
        rows = state.parse(out)["rows"]
        self.assertEqual([r["number"] for r in rows], [1, 2, 3, 4, 5, 6, 7, 8, 9])
        r9 = rows[-1]
        self.assertEqual(r9["status_tag"], "fixing")
        self.assertEqual(r9["phase"], "Owner issue #120 fix round")
        self.assertEqual(r9["verdict"], "issue #120: 47 findings")
        self.assertEqual(state.check(out), [])
        # lands inside the Phase board, before `## Verified so far`
        self.assertLess(out.index("| 9 |"), out.index("## Verified so far"))
        # idempotent: same number again returns the text unchanged
        self.assertEqual(state.add_row(out, 9, "other text"), out)

    def test_add_row_escapes_pipes_and_validates(self):
        out = state.add_row(FIXTURE, 10, "Issue #121 \nfix", status="pending", verdict="a | b")
        r10 = next(r for r in state.parse(out)["rows"] if r["number"] == 10)
        self.assertEqual(r10["verdict"], "a | b")
        self.assertEqual(r10["status_tag"], "pending")
        self.assertEqual(state.check(out), [])
        with self.assertRaises(state.StateError):
            state.add_row(FIXTURE, 10, "   ")
        with self.assertRaises(state.StateError):
            state.add_row(FIXTURE, 10, "Issue #121", status="bogus")

    def test_append_verified_appends_once(self):
        out = state.append_verified(FIXTURE, "new bullet")
        self.assertEqual(state.parse(out)["verified_bullets"], 3)
        self.assertEqual(state.check(out), [])
        # stays inside the Verified section, before the Next action header
        self.assertLess(out.index("- new bullet"), out.index("## Next action"))
        # idempotent
        self.assertEqual(state.append_verified(out, "new bullet"), out)
        self.assertEqual(state.append_verified(out, "- new bullet"), out)

    def test_append_verified_normalises_prefix_and_newlines(self):
        out = state.append_verified(FIXTURE, "line one\nline two")
        self.assertEqual(state.parse(out)["verified_bullets"], 3)
        self.assertIn("- line one line two", out)

    def test_append_verified_refuses_empty(self):
        with self.assertRaises(state.StateError):
            state.append_verified(FIXTURE, "  \n ")

    def test_set_next_action(self):
        body = "1. one\n2. two\n3. three"
        out = state.set_next_action(FIXTURE, body)
        self.assertEqual(state.parse(out)["next_action_lines"], 3)
        self.assertIn("## Next action\n\n1. one\n2. two\n3. three", out)
        self.assertEqual(state.check(out), [])
        with self.assertRaises(state.StateError):
            state.set_next_action(FIXTURE, " \n ")

    def test_edits_compose(self):
        out = state.set_updated(FIXTURE, "2026-12-24 17:10 EST")
        out = state.set_row(out, 5, status="**done**")
        out = state.append_verified(out, "composed bullet")
        out = state.set_next_action(out, "1. next")
        self.assertEqual(state.check(out), [])
        parsed = state.parse(out)
        self.assertEqual(parsed["updated"], "2026-12-24 17:10 EST")
        self.assertEqual(next(r for r in parsed["rows"] if r["number"] == 5)["status_tag"], "done")
        self.assertEqual(parsed["verified_bullets"], 3)
        self.assertEqual(parsed["next_action_lines"], 1)


class CheckTests(unittest.TestCase):
    def broken(self, old: str, new: str) -> list[str]:
        text = FIXTURE.replace(old, new)
        self.assertNotEqual(text, FIXTURE)
        return state.check(text)

    def test_missing_updated(self):
        p = self.broken("Last updated: 2026-12-24 16:49 EST (check", "Updated: 2026-12-24 16:49 EST (check")
        self.assertTrue(any("Last updated" in x for x in p))

    def test_two_updated_lines(self):
        p = self.broken("Preamble text.", "Last updated: 2026-12-24 16:49 EST\nPreamble text.")
        self.assertTrue(any("exactly one 'Last updated:'" in x for x in p))

    def test_bad_status(self):
        p = self.broken("| 6 | Phase-0 `matrix-sdk` spike | pending |", "| 6 | Phase-0 `matrix-sdk` spike | weird |")
        self.assertTrue(any("unknown status tag" in x for x in p))

    def test_rows_out_of_order(self):
        text = FIXTURE.replace("| 6 | Phase-0", "| 9 | Phase-0")
        self.assertTrue(any("out of order" in x for x in state.check(text)))

    def test_duplicate_rows(self):
        text = FIXTURE.replace("| 7 | `gateway` feature |", "| 6 | `gateway` feature |")
        self.assertTrue(any("out of order or duplicated" in x for x in state.check(text)))

    def test_missing_section(self):
        text = FIXTURE.replace("## Next action", "## Something else")
        self.assertTrue(any("'## Next action' not found" in x for x in state.check(text)))


class FileTests(unittest.TestCase):
    def test_atomic_write_and_unchanged_noop(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "state.md"
            p.write_text(FIXTURE, encoding="utf-8")
            self.assertFalse(state.write_state(p, FIXTURE, FIXTURE))
            self.assertEqual(p.read_text(encoding="utf-8"), FIXTURE)
            new = state.set_updated(FIXTURE, "2026-12-24 17:00 EST")
            self.assertTrue(state.write_state(p, new, FIXTURE))
            self.assertEqual(p.read_text(encoding="utf-8"), new)
            # no temp files left behind
            self.assertEqual(sorted(x.name for x in Path(d).iterdir()), ["state.md"])

    def test_cli_end_to_end(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "state.md"
            p.write_text(FIXTURE, encoding="utf-8")
            script = str(HERE / "state.py")

            def run(*args, stdin_text=None):
                return subprocess.run(
                    [sys.executable, script, "--state", str(p), *args],
                    capture_output=True, text=True, input=stdin_text, check=False,
                )

            r = run("show")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(json.loads(r.stdout)["rows"][4]["status_tag"], "fixing")
            self.assertEqual(run("check").returncode, 0)

            r = run("set-updated", "--time", "2026-12-24 17:05 EST")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("updated:", r.stdout)
            self.assertEqual(state.parse(p.read_text())["updated"], "2026-12-24 17:05 EST")

            # same time again -> unchanged, exit 0
            r = run("set-updated", "--time", "2026-12-24 17:05 EST")
            self.assertEqual(r.returncode, 0)
            self.assertIn("unchanged:", r.stdout)

            # missing --time and no env -> exit 2
            r = subprocess.run([sys.executable, script, "--state", str(p), "set-updated"],
                               capture_output=True, text=True, env={"PATH": "/usr/bin:/bin"})
            self.assertEqual(r.returncode, 2)

            r = run("append-verified", "--from", "-", stdin_text="cli bullet")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(state.parse(p.read_text())["verified_bullets"], 3)

            r = run("set-row", "5", "--status", "**done**", "--verdict", "LAND 0/0/0/0/0")
            self.assertEqual(r.returncode, 0, r.stderr)
            row5 = next(x for x in state.parse(p.read_text())["rows"] if x["number"] == 5)
            self.assertEqual((row5["status_tag"], row5["verdict"]), ("done", "LAND 0/0/0/0/0"))

            r = run("add-row", "9", "--phase", "Owner issue #120", "--status", "**fixing**", "--job", "`-issue120` (running)")
            self.assertEqual(r.returncode, 0, r.stderr)
            r9 = next(x for x in state.parse(p.read_text())["rows"] if x["number"] == 9)
            self.assertEqual((r9["status_tag"], r9["phase"]), ("fixing", "Owner issue #120"))
            self.assertEqual(run("add-row", "9", "--phase", "dup").stdout.count("unchanged"), 1)

            r = run("set-next-action", "--from", "-", stdin_text="1. only step")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(state.parse(p.read_text())["next_action_lines"], 1)

            self.assertEqual(run("check").returncode, 0)

    def test_cli_refuses_bad_input_without_touching_file(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "state.md"
            p.write_text(FIXTURE, encoding="utf-8")
            script = str(HERE / "state.py")
            r = subprocess.run([sys.executable, script, "--state", str(p), "set-row", "6", "--status", "nope"],
                               capture_output=True, text=True, check=False)
            self.assertEqual(r.returncode, 2)
            self.assertEqual(p.read_text(encoding="utf-8"), FIXTURE)

    def test_missing_file_errors_cleanly(self):
        with tempfile.TemporaryDirectory() as d:
            script = str(HERE / "state.py")
            r = subprocess.run([sys.executable, script, "--state", str(Path(d) / "nope.md"), "check"],
                               capture_output=True, text=True, check=False)
            self.assertEqual(r.returncode, 2)
            self.assertIn("cannot read state file", r.stderr)


class DeterminismTests(unittest.TestCase):
    def test_same_input_same_output(self):
        a = state.set_next_action(state.append_verified(state.set_row(state.set_updated(FIXTURE, "T"), 6, status="**pending**"), "b"), "1. x")
        b = state.set_next_action(state.append_verified(state.set_row(state.set_updated(FIXTURE, "T"), 6, status="**pending**"), "b"), "1. x")
        self.assertEqual(a, b)


if __name__ == "__main__":
    unittest.main(verbosity=2)
