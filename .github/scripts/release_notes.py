#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Reads the newest released version and its notes from CHANGELOG.md.

The changelog follows Keep a Changelog: each release is a level-two heading
such as "## [0.2.0] - 2026-12-23" (brackets and date optional, a leading "v"
allowed), and "## [Unreleased]" is skipped. Standard library only.

    release_notes.py version   prints the newest version, such as 0.2.0
    release_notes.py notes     prints that version's section, without its heading
    release_notes.py check     exits 0 if the changelog has a release, 1 if not
    release_notes.py newer     reads tag names (one per line) on standard input;
                               exits 0 if the newest version is newer than every
                               vA.B.C tag among them, or 1 and prints the newest tag

Every command exits 2 on an error, such as a heading that isn't a version.
Versions are ordered by SemVer precedence, so 0.3.0-beta.1 comes before 0.3.0.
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


def precedence(version):
    """A sort key that orders versions by SemVer precedence."""
    core, _, pre = version.partition("-")
    key = [tuple(int(n) for n in core.split("."))]
    if not pre:
        # A release sorts after every prerelease of the same version.
        key.append((1,))
    else:
        parts = []
        for part in pre.split("."):
            # Numeric identifiers sort before alphanumeric ones.
            parts.append((0, int(part), "") if part.isdigit() else (1, 0, part))
        key.append((0, tuple(parts)))
    return tuple(key)


def newest_tag(names):
    """The highest vA.B.C tag among names, or None."""
    tags = [n.strip() for n in names]
    tags = [t for t in tags if t.startswith("v") and VERSION.match(t[1:])]
    return max(tags, key=lambda t: precedence(t[1:]), default=None)


def newest(text):
    for version, body in releases(text):
        return version, body
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=("version", "notes", "check", "newer"))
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
    elif args.command == "newer":
        highest = newest_tag(sys.stdin)
        if highest is not None and precedence(version) <= precedence(highest[1:]):
            print(highest)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
