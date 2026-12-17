#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Check that release downloads carry the license files and both programs.

v0.3.28 to v0.3.32 shipped without CREDITS.md and THIRD-PARTY-LICENSES.txt.
The release workflow runs this on every .tar.gz and .zip it builds, so a
download missing one of them fails the build instead of being published.

Usage: python3 scripts/check_release_bundle.py dist/*.tar.gz dist/*.zip
"""

import sys
import tarfile
import zipfile
from pathlib import PurePosixPath

REQUIRED = ("README.md", "LICENSE", "LEGAL.md", "CREDITS.md", "THIRD-PARTY-LICENSES.txt",
            "BRING-YOUR-OWN-GAME-FILES.txt")
PROGRAMS = ("unrealizer", "unrealizer-viewer")
# THIRD-PARTY-LICENSES.txt lists hundreds of crates; a short one means the script failed.
MIN_NOTICES_BYTES = 50_000


def members(path: str) -> dict[str, int]:
    if path.endswith((".tar.gz", ".tgz")):
        with tarfile.open(path) as t:
            return {PurePosixPath(m.name).name: m.size for m in t.getmembers() if m.isfile()}
    if path.endswith(".zip"):
        with zipfile.ZipFile(path) as z:
            return {PurePosixPath(i.filename.replace("\\", "/")).name: i.file_size for i in z.infolist()
                    if not i.is_dir()}
    raise SystemExit(f"{path}: not a .tar.gz or .zip")


def check(path: str) -> list[str]:
    files = members(path)
    windows = path.endswith(".zip")
    problems = [f"missing {name}" for name in REQUIRED if name not in files]
    for prog in PROGRAMS:
        name = prog + (".exe" if windows else "")
        if name not in files:
            problems.append(f"missing {name}")
    if files.get("THIRD-PARTY-LICENSES.txt", MIN_NOTICES_BYTES) < MIN_NOTICES_BYTES:
        problems.append(f"THIRD-PARTY-LICENSES.txt is only {files['THIRD-PARTY-LICENSES.txt']} bytes")
    return problems


def main(paths: list[str]) -> int:
    if not paths:
        print(__doc__)
        return 2
    bad = 0
    for path in paths:
        problems = check(path)
        bad += bool(problems)
        print(f"{path}: " + ("; ".join(problems) if problems else f"all {len(REQUIRED) + len(PROGRAMS)} files present"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
