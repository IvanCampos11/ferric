#!/usr/bin/env python3
"""Stamp a release version into the project's version files.

Usage: set_version.py v1.2.3[-rc.1] FILE...

Supported files: Cargo.toml (also updates the package's entry in the
Cargo.lock next to it, so `--locked` builds still work), package.json,
package-lock.json (top-level entries only) and tauri.conf.json.
Release builds call this before compiling, so the binary reports the tag's
version. The versions committed to git are only used for local builds.
"""
import json
import re
import sys
from pathlib import Path

if len(sys.argv) < 3:
    sys.exit(__doc__)
version = sys.argv[1].removeprefix("v")
if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", version):
    sys.exit(f"not a semver version: {version}")


def cargo(path):
    text = path.read_text()
    name = re.search(r'(?ms)^\[package\].*?^name\s*=\s*"([^"]+)"', text)
    text, n = re.subn(r'(?ms)(^\[package\].*?^version\s*=\s*)"[^"]*"', rf'\g<1>"{version}"', text, count=1)
    if n != 1 or not name:
        sys.exit(f"no [package] version in {path}")
    path.write_text(text)
    lock = path.with_name("Cargo.lock")
    if lock.exists():
        lt, n = re.subn(rf'(name = "{re.escape(name.group(1))}"\nversion = )"[^"]*"', rf'\g<1>"{version}"', lock.read_text())
        if n != 1:
            sys.exit(f"{name.group(1)} not found in {lock}")
        lock.write_text(lt)


def json_file(path):
    data = json.loads(path.read_text())
    data["version"] = version
    if path.name == "package-lock.json" and "" in data.get("packages", {}):
        data["packages"][""]["version"] = version
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")


for f in sys.argv[2:]:
    p = Path(f)
    if p.name == "Cargo.toml":
        cargo(p)
    elif p.suffix == ".json":
        json_file(p)
    else:
        sys.exit(f"don't know how to stamp {p}")
    print(f"{p}: {version}")
