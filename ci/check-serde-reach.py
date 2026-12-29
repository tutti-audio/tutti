#!/usr/bin/env python3
"""Checks that the `serde` feature of each tutti crate turns on that of the tutti crates it re-exports.

Run from the root of a repository whose Cargo.lock has the tutti-audio crates. It reads the sources
cargo has fetched, prints each feature line that is missing, and exits with 1 if there is one.
"""

import json
import pathlib
import re
import subprocess
import sys

REEXPORT = re.compile(r"^\s*pub use (?:::)?(tutti_\w+|arc_lend)\b", re.MULTILINE)

output = subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--all-features", "--locked"],
    check=True, capture_output=True, text=True,
).stdout
packages = {
    package["name"]: package
    for package in json.loads(output)["packages"]
    if package["source"] is None or "github.com/tutti-audio/" in package["source"]
}

missing = []
for name, package in sorted(packages.items()):
    enabled = package["features"].get("serde")
    if enabled is None:
        continue
    source = pathlib.Path(package["manifest_path"]).parent / "src"
    shown = {
        crate.replace("_", "-")
        for file in source.rglob("*.rs")
        for crate in REEXPORT.findall(file.read_text(encoding="utf-8"))
    }
    for dependency in package["dependencies"]:
        other = dependency["name"]
        if dependency["kind"] is not None or other not in shown or other not in packages:
            continue
        if "serde" not in packages[other]["features"] or "serde" in dependency["features"]:
            continue
        line = f"{other}{'?' if dependency['optional'] else ''}/serde"
        if line not in enabled and f"{other}/serde" not in enabled:
            missing.append(f'{name}: add "{line}" to the feature serde')

print(*missing, sep="\n")
print(f"check-serde-reach: {len(packages)} tutti crates, {len(missing)} finding(s)")
sys.exit(bool(missing))
