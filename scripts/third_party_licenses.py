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

# Code vendored into or adapted for Unrealizer's own crates (see CREDITS.md).
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
INCLUDED = (
    ("lzxd 0.2.7 (vendored, modified)", "https://github.com/Lonami/lzxd",
     "crates/unrealizer-core/src/compression/lzxd/LICENSE-MIT"),
    ("UE Viewer (format code adapted)", "https://github.com/gildor2/UEViewer",
     "third-party/UEViewer-LICENSE.txt"),
    ("Animation Compression Library (decoder adapted)", "https://github.com/nfrechette/acl",
     "third-party/ACL-LICENSE.txt"),
)


MIT_TEXT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""

BSD3_TEXT = """Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
"""


def find_apache_text(packages):
    """Full Apache-2.0 text, taken from a shipped crate that bundles it."""
    for p in packages:
        folder = os.path.dirname(p["manifest_path"])
        for entry in ("LICENSE-APACHE", "LICENSE-APACHE.md", "LICENSE-APACHE-2.0"):
            path = os.path.join(folder, entry)
            if os.path.isfile(path):
                with open(path, encoding="utf-8", errors="replace") as fh:
                    text = fh.read()
                if "Apache License" in text and "Version 2.0" in text:
                    return text.rstrip() + "\n"
    return None


def write_standard_license(out, package, apache_text):
    """For a crate that ships no license file: its authors plus the standard text."""
    license = package.get("license") or ""
    authors = ", ".join(a.split(" <")[0] for a in package.get("authors") or [])
    holder = authors or f"the {package['name']} authors"
    out.write("This crate's package includes no license file; the standard text follows.\n\n")
    options = [x.strip("() ") for x in license.replace("/", " OR ").split(" OR ")]
    if "MIT" in options:
        out.write(f"Copyright (c) {holder}\n\n{MIT_TEXT}\n")
    elif "BSD-3-Clause" in options:
        out.write(f"Copyright (c) {holder}\n\n{BSD3_TEXT}\n")
    elif "Apache-2.0" in options and apache_text:
        out.write(f"Copyright (c) {holder}\n\n{apache_text}\n")
    else:
        out.write(f"License: {license}. Authors: {holder}.\n\n")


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

    apache_text = find_apache_text(shipped)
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
                write_standard_license(out, p, apache_text)
            for path in files:
                out.write(f"--- {os.path.basename(path)} ---\n")
                with open(path, encoding="utf-8", errors="replace") as fh:
                    out.write(fh.read().rstrip() + "\n\n")
        out.write("\n" + "=" * 78 + "\n")
        out.write("Code from other projects included in Unrealizer's own crates\n")
        out.write("=" * 78 + "\n")
        for name, source, rel in INCLUDED:
            out.write(f"\n{name}\nSource: {source}\n\n")
            with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
                out.write(fh.read().rstrip() + "\n")

    print(f"wrote {args.out}: {len(shipped)} crates, {len(missing)} without a bundled license file")
    for name in missing:
        print(f"  no license file (standard text used): {name}", file=sys.stderr)


if __name__ == "__main__":
    main()
