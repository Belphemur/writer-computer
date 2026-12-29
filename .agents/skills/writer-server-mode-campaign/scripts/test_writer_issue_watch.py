#!/usr/bin/env python3
"""Tests for writer_issue_watch.py (stdlib unittest; `gh` is faked, no network)."""
import contextlib
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import writer_issue_watch as watch  # noqa: E402

ISSUE = (
    '[{"number": 121, "title": "t", "createdAt": "d", "url": "u", "state": "OPEN",'
    ' "author": {"login": "a"}}]'
)


def run(args, code=0, out="", err=""):
    """`main` with `gh` answering `out`: its exit code and what it printed."""
    done = subprocess.CompletedProcess([], code, out, err)
    printed = io.StringIO()
    with (
        mock.patch.object(watch.subprocess, "run", return_value=done),
        mock.patch.object(watch.time, "sleep"),
        contextlib.redirect_stdout(printed),
        contextlib.redirect_stderr(printed),
    ):
        return watch.main(args), printed.getvalue()


class Watch(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.state = Path(d.name) / "s.json"
        self.args = ["--state", str(self.state)]

    def test_a_failed_call_is_not_no_new_issue(self):
        for code, out in ((1, ""), (0, "not json")):
            got, printed = run([*self.args, "--once"], code, out, "HTTP 401")
            self.assertEqual(got, 2, printed)
            self.assertNotIn("no new issue", printed)
        self.assertEqual(run(self.args, 1)[0], 2, "the loop gives up in the end")
        self.assertFalse(self.state.exists())

    def test_a_new_issue_is_told_once(self):
        got, printed = run([*self.args, "--once"], out=ISSUE)
        self.assertEqual((got, "#121" in printed), (0, True))
        got, printed = run([*self.args, "--once"], out=ISSUE)
        self.assertEqual((got, "no new issue" in printed), (1, True))


if __name__ == "__main__":
    unittest.main()
