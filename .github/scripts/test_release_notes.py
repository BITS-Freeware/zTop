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


if __name__ == "__main__":
    unittest.main()
