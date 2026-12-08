#!/usr/bin/env python3
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Writes the Flatpak manifest's crate sources from desktop/Cargo.lock (decision 0083).

    desktop/packaging/flatpak/cargo-sources.py          # rewrite cargo-sources.json
    desktop/packaging/flatpak/cargo-sources.py --check  # fail if it is out of date

flatpak-builder builds without the network, so every crate the lockfile names is listed
here as a crates.io download with the checksum Cargo.lock already pins, unpacked into
cargo/vendor/, and cargo is pointed at that directory. Only crates.io crates are
supported: the lockfile has no git or other registry sources, and this fails if one
appears. Run it whenever desktop/Cargo.lock changes; scripts/check.sh runs --check.
"""
import json
import pathlib
import sys
import tomllib

HERE = pathlib.Path(__file__).resolve().parent
LOCK = HERE.parent.parent / "Cargo.lock"
OUT = HERE / "cargo-sources.json"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
CONFIG = """[source.vendored-sources]
directory = "cargo/vendor"

[source.crates-io]
replace-with = "vendored-sources"
"""


def sources():
    lock = tomllib.loads(LOCK.read_text())
    out = []
    for pkg in sorted(lock["package"], key=lambda p: (p["name"], p["version"])):
        source = pkg.get("source")
        if source is None:
            continue  # a path crate of this repository
        if source != CRATES_IO:
            sys.exit(f"{pkg['name']} {pkg['version']} comes from {source}; only crates.io is supported")
        name, version, checksum = pkg["name"], pkg["version"], pkg["checksum"]
        dest = f"cargo/vendor/{name}-{version}"
        out.append({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            "sha256": checksum,
            "dest": dest,
        })
        # Cargo checks a vendored crate against this file; an empty file list skips the
        # per-file sums, and the archive's own sha256 above already covers every file.
        out.append({
            "type": "inline",
            "contents": json.dumps({"package": checksum, "files": {}}),
            "dest": dest,
            "dest-filename": ".cargo-checksum.json",
        })
    out.append({"type": "inline", "contents": CONFIG, "dest": "cargo", "dest-filename": "config.toml"})
    return json.dumps(out, indent=2) + "\n"


def main():
    text = sources()
    if sys.argv[1:] == ["--check"]:
        if not OUT.exists() or OUT.read_text() != text:
            sys.exit(f"{OUT.name} is out of date with desktop/Cargo.lock: run {pathlib.Path(__file__).name}")
        print(f"{OUT.name} matches desktop/Cargo.lock")
    elif sys.argv[1:]:
        sys.exit(__doc__)
    else:
        OUT.write_text(text)
        print(f"wrote {OUT}")


main()
