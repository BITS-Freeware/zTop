#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests for release_notes.py. Run: python3 -I .github/scripts/test_release_notes.py"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import release_notes as rn  # noqa: E402

KEEP = """# Changelog

Intro text.

## [Unreleased]

- Not out yet.

## [0.2.0] - 2026-12-23

### Security

- Fixed a crash.

## [0.1.0] - 2026-12-01

- First release.

[0.2.0]: https://example.com/compare/v0.1.0...v0.2.0
[0.1.0]: https://example.com/releases/tag/v0.1.0
"""


class ReleaseNotesTests(unittest.TestCase):
    def test_newest_skips_unreleased(self):
        version, body = rn.newest(KEEP)
        self.assertEqual(version, "0.2.0")
        self.assertEqual(body, "### Security\n\n- Fixed a crash.")

    def test_link_references_end_the_last_section(self):
        found = list(rn.releases(KEEP))
        self.assertEqual([v for v, _ in found], ["0.2.0", "0.1.0"])
        self.assertEqual(found[1][1], "- First release.")

    def test_plain_and_v_headings(self):
        self.assertEqual(rn.newest("## v1.4.2\n\n- x\n")[0], "1.4.2")
        self.assertEqual(rn.newest("## 1.4.2 - 2027-01-01\n- x\n")[0], "1.4.2")

    def test_prerelease(self):
        self.assertEqual(rn.newest("## [0.3.0-beta.1] - 2027-01-02\n- x\n")[0], "0.3.0-beta.1")

    def test_no_release(self):
        self.assertIsNone(rn.newest("# Changelog\n\n## [Unreleased]\n- x\n"))

    def test_bad_heading_is_an_error(self):
        with self.assertRaises(ValueError):
            rn.newest("## Next release\n- x\n")

    def test_release_sorts_after_its_prereleases(self):
        order = ["0.2.9", "0.3.0-alpha", "0.3.0-alpha.1", "0.3.0-alpha.beta",
                 "0.3.0-beta.2", "0.3.0-beta.11", "0.3.0-rc.1", "0.3.0", "0.10.0"]
        self.assertEqual(sorted(reversed(order), key=rn.precedence), order)

    def test_newest_tag(self):
        tags = ["v0.3.0-beta.1\n", "v0.3.0\n", "v0.2.0\n", "latest\n", "v1\n"]
        self.assertEqual(rn.newest_tag(tags), "v0.3.0")
        self.assertIsNone(rn.newest_tag(["nightly"]))

    def test_newer_command(self):
        import io
        import tempfile
        with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as f:
            f.write("## [0.3.0] - 2027-01-05\n- x\n")
        try:
            def run(tags):
                old_in, old_out = sys.stdin, sys.stdout
                sys.stdin, sys.stdout = io.StringIO(tags), io.StringIO()
                try:
                    return rn.main(["newer", "--file", f.name]), sys.stdout.getvalue()
                finally:
                    sys.stdin, sys.stdout = old_in, old_out
            self.assertEqual(run("v0.2.0\nv0.3.0-beta.1\n"), (0, ""))
            self.assertEqual(run(""), (0, ""))
            self.assertEqual(run("v0.3.0\n"), (1, "v0.3.0\n"))
            self.assertEqual(run("v0.4.0-beta.1\n"), (1, "v0.4.0-beta.1\n"))
        finally:
            os.unlink(f.name)

    def test_bad_heading_exits_2(self):
        import tempfile
        with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as f:
            f.write("## 0.3 \u2014 x\n- x\n")
        try:
            self.assertEqual(rn.main(["check", "--file", f.name]), 2)
        finally:
            os.unlink(f.name)


if __name__ == "__main__":
    unittest.main()
