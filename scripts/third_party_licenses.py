#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Write THIRD-PARTY-LICENSES.txt for the crates compiled into the release binaries.

Most dependencies are MIT, Apache-2.0, BSD, Zlib or font licenses, which ask
that their notice travel with binary copies. Release packages include the file
this script writes next to LICENSE.

Usage: python3 scripts/third_party_licenses.py [--target TRIPLE] [--out PATH]
"""

import argparse
import json
import os
import subprocess
import sys

ROOTS = ("unrealizer-cli", "unrealizer-viewer")
LICENSE_PREFIXES = ("license", "licence", "copying", "notice", "copyright", "unlicense")


def license_files(manifest_path, declared):
    folder = os.path.dirname(manifest_path)
    found = []
    if declared:
        path = os.path.join(folder, declared)
        if os.path.isfile(path):
            found.append(path)
    for entry in sorted(os.listdir(folder)):
        path = os.path.join(folder, entry)
        if os.path.isfile(path) and entry.lower().startswith(LICENSE_PREFIXES) and path not in found:
            found.append(path)
    # Bundled fonts and similar assets keep their licenses in a subfolder.
    fonts = os.path.join(folder, "fonts")
    if os.path.isdir(fonts):
        for entry in sorted(os.listdir(fonts)):
            if entry.lower().endswith(".txt"):
                found.append(os.path.join(fonts, entry))
    return found


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", help="Rust target triple to filter platform-specific crates")
    parser.add_argument("--out", default="THIRD-PARTY-LICENSES.txt")
    args = parser.parse_args()

    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if args.target:
        cmd += ["--filter-platform", args.target]
    meta = json.loads(subprocess.check_output(cmd))

    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    workspace = set(meta["workspace_members"])

    # Walk normal (non-dev, non-build) dependencies from the shipped binaries.
    queue = [pid for pid in workspace if packages[pid]["name"] in ROOTS]
    seen = set()
    while queue:
        pid = queue.pop()
        if pid in seen:
            continue
        seen.add(pid)
        for dep in nodes[pid]["deps"]:
            if any(k.get("kind") is None for k in dep["dep_kinds"]):
                queue.append(dep["pkg"])

    shipped = sorted(
        (packages[pid] for pid in seen - workspace),
        key=lambda p: (p["name"], p["version"]),
    )

    missing = []
    with open(args.out, "w", encoding="utf-8", newline="\n") as out:
        out.write("Third-party software in Unrealizer\n")
        out.write("==================================\n\n")
        out.write(
            "Unrealizer itself is licensed under the GNU GPL v3.0 or later (see LICENSE).\n"
            "The release binaries also contain the following open source crates, each\n"
            "under its own license, reproduced below as their authors require.\n\n"
        )
        for p in shipped:
            out.write(f"{p['name']} {p['version']}: {p.get('license') or 'see license text'}\n")
        for p in shipped:
            out.write("\n" + "=" * 78 + "\n")
            out.write(f"{p['name']} {p['version']}\n")
            out.write(f"License: {p.get('license') or 'see below'}\n")
            if p.get("repository"):
                out.write(f"Source: {p['repository']}\n")
            out.write("=" * 78 + "\n\n")
            files = license_files(p["manifest_path"], p.get("license_file"))
            if not files:
                missing.append(f"{p['name']} {p['version']}")
                out.write(
                    "No license file is included in this crate's package. Its license is\n"
                    f"{p.get('license')}; the standard text of that license applies.\n"
                )
            for path in files:
                out.write(f"--- {os.path.basename(path)} ---\n")
                with open(path, encoding="utf-8", errors="replace") as fh:
                    out.write(fh.read().rstrip() + "\n\n")

    print(f"wrote {args.out}: {len(shipped)} crates, {len(missing)} without a bundled license file")
    for name in missing:
        print(f"  no license file: {name}", file=sys.stderr)


if __name__ == "__main__":
    main()
