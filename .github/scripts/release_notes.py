#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Reads the newest released version and its notes from CHANGELOG.md.

The changelog follows Keep a Changelog: each release is a level-two heading
such as "## [0.2.0] - 2026-12-23" (brackets and date optional, a leading "v"
allowed), and "## [Unreleased]" is skipped. Standard library only.

    release_notes.py version   prints the newest version, such as 0.2.0
    release_notes.py notes     prints that version's section, without its heading
    release_notes.py check     exits 0 if the changelog has a release, 1 if not

--file names another changelog (default CHANGELOG.md).
"""

import argparse
import re
import sys

HEADING = re.compile(r"^##\s+\[?v?(?P<version>[^\]\s]+)\]?(?:\s+-\s+.*)?\s*$")
VERSION = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$")


def releases(text):
    """Yields (version, body) for each release section, newest first as written."""
    version, body = None, []
    for line in text.splitlines():
        m = HEADING.match(line)
        if line.startswith("## ") and not m:
            raise ValueError(f"changelog heading {line.strip()!r} is not a version A.B.C")
        if m:
            if version is not None:
                yield version, "\n".join(body).strip("\n")
            name = m.group("version")
            if name.lower() == "unreleased":
                version, body = None, []
                continue
            if not VERSION.match(name):
                raise ValueError(f"changelog heading {line.strip()!r} is not a version A.B.C")
            version, body = name, []
        elif version is not None:
            # A link-reference block ("[0.2.0]: https://...") ends the last section.
            if re.match(r"^\[[^\]]+\]:\s+\S", line):
                yield version, "\n".join(body).strip("\n")
                version, body = None, []
                continue
            body.append(line)
    if version is not None:
        yield version, "\n".join(body).strip("\n")


def newest(text):
    for version, body in releases(text):
        return version, body
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=("version", "notes", "check"))
    parser.add_argument("--file", default="CHANGELOG.md")
    args = parser.parse_args(argv)
    try:
        with open(args.file, encoding="utf-8") as f:
            found = newest(f.read())
    except (OSError, ValueError) as e:
        print(f"release_notes: {e}", file=sys.stderr)
        return 2
    if found is None:
        if args.command == "check":
            return 1
        print(f"release_notes: {args.file} has no released version", file=sys.stderr)
        return 2
    version, body = found
    if args.command == "version":
        print(version)
    elif args.command == "notes":
        print(body if body.strip() else f"Version {version}.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
