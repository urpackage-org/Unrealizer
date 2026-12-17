#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Stop a pull request from silently deleting or rolling back project files.

PR #148 was committed from an old copy of the repo. Its diff deleted ~100
files (CONTRIBUTING, CREDITS, the user guide, release scripts) and nobody
noticed until days later. This check fails when a PR:

  * is behind the base branch (merge or rebase on the latest main first);
  * deletes a protected file (list below);
  * deletes more than MAX_DELETED files in total.

A deletion that is intended passes once the PR has the `allow-deletions`
label. CI runs this on every PR; `release.py` runs the same check before it
merges anything.

    python3 scripts/pr_guard.py --base origin/main [--head HEAD] [--allow-deletions]
"""
from __future__ import annotations

import argparse
import subprocess
import sys

PROTECTED = (
    "AGENTS.md", "CLAUDE.md", "CODE_OF_CONDUCT.md", "CONTRIBUTING.md", "SECURITY.md",
    "ROADMAP.md", "CHANGELOG.md", "CREDITS.md", "LICENSE", "LEGAL.md", "README.md",
    "Cargo.toml", "deny.toml",
)
PROTECTED_DIRS = (
    ".github/", "docs/guide/", "scripts/", "third-party/", "packaging/", "blender/",
)
MAX_DELETED = 20


def git(*args: str) -> str:
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def is_protected(path: str) -> bool:
    return path in PROTECTED or path.startswith(PROTECTED_DIRS)


def problems(deleted: list[str], behind: int) -> list[str]:
    out = []
    if behind:
        out.append(f"The branch is {behind} commit(s) behind the base. Merge or rebase on the latest main, "
                   "then check the diff again.")
    hit = [p for p in deleted if is_protected(p)]
    if hit:
        out.append("The PR deletes protected files:\n" + "\n".join(f"  - {p}" for p in hit))
    if len(deleted) > MAX_DELETED:
        out.append(f"The PR deletes {len(deleted)} files (limit {MAX_DELETED}).")
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--base", required=True, help="base ref, e.g. origin/main")
    ap.add_argument("--head", default="HEAD")
    ap.add_argument("--allow-deletions", action="store_true",
                    help="the PR has the allow-deletions label: skip the deletion checks")
    a = ap.parse_args()

    behind = int(git("rev-list", "--count", f"{a.head}..{a.base}").strip())
    merge_base = git("merge-base", a.base, a.head).strip()
    deleted = git("diff", "--name-only", "--diff-filter=D", merge_base, a.head).split()
    if a.allow_deletions:
        deleted = []
    found = problems(deleted, behind)
    for p in found:
        print(f"::error::{p.splitlines()[0]}")
        print(p)
    if found:
        print("\nIf every deletion is intended, add the `allow-deletions` label and say why in the PR.")
        return 1
    print(f"OK: up to date with {a.base}, no protected files deleted.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
