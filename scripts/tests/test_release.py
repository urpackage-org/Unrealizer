# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Regression tests for scripts/release.py base-SHA pinning and branch tidying."""

import argparse
import base64
import sys
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import release as rel  # noqa: E402


class ReleaseScriptTests(unittest.TestCase):
    def test_step_bump_pins_base_sha_across_confirmation(self):
        files = {p: (ROOT / p).read_text(encoding="utf-8") for p in rel.VERSION_FILES}
        state = {"SHA_A": dict(files), "SHA_B": dict(files)}
        state["SHA_B"]["README.md"] += "\nMERGED_WHILE_WAITING\n"
        main_sha = ["SHA_A"]
        sent: dict[str, object] = {}

        def fake_gh(args, user=None, data=None, ok404=False):
            if args[0] == "-X":
                return None
            ep = args[0]
            if "/contents/" in ep:
                path, ref = ep.split("/contents/")[1].split("?ref=")
                resolved = main_sha[0] if ref == "main" else ref
                return {
                    "content": base64.b64encode(
                        state[resolved][path].encode("utf-8")
                    ).decode("ascii")
                }
            if ep.endswith("/git/ref/heads/main"):
                return {"object": {"sha": main_sha[0]}}
            if "/pulls?" in ep:
                return []
            if "/git/ref/heads/" in ep:
                return None
            if "/git/commits/" in ep:
                return {"tree": {"sha": f"tree_{ep.rsplit('/', 1)[-1]}"}}
            if ep.endswith("/git/trees"):
                sent["tree"] = data
                return {"sha": "TREE_NEW"}
            if ep.endswith("/git/commits"):
                sent["commit"] = data
                return {"sha": "COMMIT_NEW"}
            if ep.endswith("/pulls"):
                return {"number": 1, "html_url": "u", "head": {"sha": "COMMIT_NEW"}}
            if ep.startswith("repos/") and ep.count("/") == 2:
                return {"default_branch": "main"}
            return {}

        asked: list[str] = []

        def fake_ok(_self, what):
            asked.append(what)
            # Simulate a concurrent merge landing on main while waiting for approval.
            main_sha[0] = "SHA_B"
            return len(asked) == 1

        args = argparse.Namespace(dry_run=False, yes=False, gh_user=None, timeout=1)
        with (
            unittest.mock.patch.object(rel, "gh", side_effect=fake_gh),
            unittest.mock.patch.object(rel.Run, "ok", fake_ok),
            unittest.mock.patch.object(rel.Run, "wait_checks", lambda *_a: None),
            unittest.mock.patch.object(rel.Run, "guard", lambda *_a: None),
        ):
            rel.Run(args).step_bump("9.9.9")

        self.assertIn("commit", sent)
        self.assertEqual(sent["commit"]["parents"], ["SHA_A"])
        self.assertEqual(sent["tree"]["base_tree"], "tree_SHA_A")

    def test_tidy_branches_keeps_branch_whose_tip_advanced_past_merged_pr(self):
        deleted: list[str] = []
        prs = {
            "moved": {
                "number": 1,
                "state": "closed",
                "merged_at": "2026-12-24T00:00:00Z",
                "head": {"sha": "OLD_SHA", "ref": "moved"},
            },
            "same": {
                "number": 2,
                "state": "closed",
                "merged_at": "2026-12-24T00:00:00Z",
                "head": {"sha": "SAME_SHA", "ref": "same"},
            },
            "gone": {
                "number": 3,
                "state": "closed",
                "merged_at": "2026-12-24T00:00:00Z",
                "head": {"sha": "GONE_SHA", "ref": "gone"},
            },
        }
        # Branch list still shows OLD_SHA for `moved`, while the live ref lookup
        # returns NEW_SHA (proving tidy-branches rechecks the live ref).
        listed = {"moved": "OLD_SHA", "same": "SAME_SHA", "gone": "GONE_SHA"}
        live = {"moved": "NEW_SHA", "same": "SAME_SHA", "gone": None}

        def fake_gh(args, user=None, data=None, ok404=False):
            if args[0] == "-X":
                deleted.append(args[2])
                return None
            ep = args[0]
            if "/branches?" in ep:
                return [
                    {"name": "main", "commit": {"sha": "MAIN_SHA"}},
                    {"name": "moved", "commit": {"sha": listed["moved"]}},
                    {"name": "same", "commit": {"sha": listed["same"]}},
                    {"name": "gone", "commit": {"sha": listed["gone"]}},
                ]
            if "/pulls?" in ep:
                branch = ep.split("head=")[1].split("&")[0].split(":", 1)[1]
                return [prs[branch]]
            if "/git/ref/heads/" in ep:
                branch = ep.rsplit("/", 1)[-1]
                sha = live[branch]
                return None if sha is None else {"object": {"sha": sha}}
            if ep.startswith("repos/") and ep.count("/") == 2:
                return {"default_branch": "main"}
            return {}

        with unittest.mock.patch.object(rel, "gh", side_effect=fake_gh):
            rc = rel.cmd_tidy_branches(argparse.Namespace(gh_user=None, yes=True))

        self.assertEqual(rc, 0)
        self.assertEqual(deleted, [f"repos/{rel.REPO}/git/refs/heads/same"])


if __name__ == "__main__":
    unittest.main()
