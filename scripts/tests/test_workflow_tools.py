#!/usr/bin/env python3
"""Unit tests for `scripts/showcase_build.py` and `scripts/wait-ci.py`."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

try:
    from PIL import Image

    HAS_PIL = True
except ImportError:
    HAS_PIL = False

REPO_ROOT = Path(__file__).resolve().parents[2]


def load_module(name: str, rel_path: str):
    spec = importlib.util.spec_from_file_location(name, REPO_ROOT / rel_path)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


SHOWCASE = load_module("showcase_build", "scripts/showcase_build.py")
WAIT_CI = load_module("wait_ci", "scripts/wait-ci.py")


class ShowcaseBuildTests(unittest.TestCase):
    def test_real_manifest_is_valid(self) -> None:
        items = SHOWCASE.load_manifest(REPO_ROOT)
        self.assertEqual(len(items), 10)
        slugs = {i["slug"] for i in items}
        self.assertEqual(len(slugs), 10)
        for i in items:
            self.assertTrue((REPO_ROOT / i["recipe"]).is_file(), i["recipe"])

    def test_manifest_rejects_path_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bad = root / "manifest.json"
            bad.write_text(
                json.dumps(
                    {
                        "items": [
                            {
                                "slug": "../escape",
                                "group": "characters",
                                "recipe": "docs/recipes/examples/x.recipe.json",
                                "gltf": "X.gltf",
                                "style": "neon",
                                "shot": "front",
                                "orbit": 0,
                                "title": "X",
                                "subtitle": "Y",
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                SHOWCASE.load_manifest(root, bad)

    def test_preview_does_not_overwrite_tracked_showcases(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rec = root / "docs/recipes/examples/a.recipe.json"
            rec.parent.mkdir(parents=True)
            rec.write_text("{}", encoding="utf-8")
            tracked_png = root / "docs/showcases/weapons/a.png"
            tracked_png.parent.mkdir(parents=True)
            tracked_png.write_bytes(b"REAL_1080P")
            manifest = root / "scripts/showcases.json"
            manifest.parent.mkdir(parents=True)
            manifest.write_text(
                json.dumps(
                    {
                        "items": [
                            {
                                "slug": "a",
                                "group": "weapons",
                                "recipe": "docs/recipes/examples/a.recipe.json",
                                "gltf": "A.gltf",
                                "style": "neon",
                                "shot": "side",
                                "orbit": 60,
                                "title": "A",
                                "subtitle": "S",
                            }
                        ]
                    }
                ),
                encoding="utf-8",
            )
            preview_dir = root / "previews"

            def fake_run(cmd, capture_output=False, text=False):
                if cmd[1] == "mix":
                    out_dir = Path(cmd[cmd.index("-o") + 1])
                    out_dir.mkdir(parents=True, exist_ok=True)
                    (out_dir / "A.gltf").write_text("{}", encoding="utf-8")
                elif cmd[1] == "render":
                    out_png = Path(cmd[cmd.index("-o") + 1])
                    out_png.write_bytes(b"PREVIEW_PNG")
                return mock.Mock(returncode=0, stdout="", stderr="")

            with mock.patch.object(SHOWCASE, "find_unrealizer_bin", return_value="unrealizer"), mock.patch.object(
                SHOWCASE.subprocess, "run", side_effect=fake_run
            ):
                # Must refuse --preview-dir inside docs/showcases.
                rc_bad = SHOWCASE.cmd_build(
                    root, None, preview=True, preview_dir=root / "docs/showcases/tmp", no_gallery=False, check_normals=False
                )
                self.assertEqual(rc_bad, 2)
                rc_ok = SHOWCASE.cmd_build(
                    root, ["a"], preview=True, preview_dir=preview_dir, no_gallery=False, check_normals=False
                )
                self.assertEqual(rc_ok, 0)
            self.assertEqual(tracked_png.read_bytes(), b"REAL_1080P")
            self.assertTrue((preview_dir / "a-preview.png").is_file())

    def test_sync_hub_rejects_missing_hub_index(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bad_hub = Path(tmp) / "typo-hub"
            self.assertEqual(SHOWCASE.cmd_sync_hub(REPO_ROOT, bad_hub), 1)
            self.assertFalse(bad_hub.exists())

    @unittest.skipUnless(HAS_PIL, "Pillow not installed")
    def test_contact_sheet_composites_grid(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            items = []
            for idx, slug in enumerate(("alpha", "beta", "gamma")):
                p = root / f"{slug}.png"
                Image.new("RGB", (64, 36), (idx * 60, 80, 140)).save(p)
                items.append({"slug": slug, "group": "weapons"})
            out = root / "sheet.png"
            SHOWCASE.build_contact_sheet(
                items,
                lambda item: root / f"{item['slug']}.png",
                out,
                cols=2,
                tile_w=100,
                tile_h=50,
            )
            self.assertTrue(out.is_file())
            with Image.open(out) as sheet:
                self.assertEqual(sheet.size, (200, 2 * (50 + 26)))


class WaitCiTests(unittest.TestCase):
    def test_diff_job_states_emits_only_changes(self) -> None:
        run = {
            "workflowName": "CI",
            "jobs": [
                {"databaseId": 1, "name": "fmt", "status": "completed", "conclusion": "success"},
                {"databaseId": 2, "name": "build", "status": "in_progress", "conclusion": ""},
            ],
        }
        lines1, states1 = WAIT_CI.diff_job_states("123", run, {})
        self.assertEqual(
            lines1,
            [
                "[CI #123] fmt -> completed:success",
                "[CI #123] build -> in_progress",
            ],
        )
        lines2, states2 = WAIT_CI.diff_job_states("123", run, states1)
        self.assertEqual(lines2, [])
        run["jobs"][1]["status"] = "completed"
        run["jobs"][1]["conclusion"] = "failure"
        lines3, _ = WAIT_CI.diff_job_states("123", run, states2)
        self.assertEqual(lines3, ["[CI #123] build -> completed:failure"])

    def test_summarize_runs_tracks_completion_and_failures(self) -> None:
        pending = {"1": {"status": "in_progress", "conclusion": ""}}
        self.assertEqual(WAIT_CI.summarize_runs(pending), (False, True, []))
        skipped_ok = {"1": {"status": "completed", "conclusion": "skipped"}}
        self.assertEqual(WAIT_CI.summarize_runs(skipped_ok), (True, True, []))
        mixed = {
            "1": {"status": "completed", "conclusion": "success"},
            "2": {"status": "completed", "conclusion": "failure"},
        }
        self.assertEqual(WAIT_CI.summarize_runs(mixed), (True, False, ["2"]))

    def test_main_retries_transient_error_then_succeeds(self) -> None:
        ok_run = {
            "status": "completed",
            "conclusion": "success",
            "workflowName": "CI",
            "url": "https://example.invalid/run/100",
            "jobs": [{"databaseId": 1, "name": "test", "status": "completed", "conclusion": "success"}],
        }
        with mock.patch.object(
            WAIT_CI, "fetch_run", side_effect=[RuntimeError("net blip"), ok_run]
        ), mock.patch.object(WAIT_CI.time, "sleep"):
            rc = WAIT_CI.main(["100", "--repo", "urpackage-org/Unrealizer", "--interval", "1"])
        self.assertEqual(rc, 0)

    def test_rejects_flag_like_run_id(self) -> None:
        with self.assertRaises(SystemExit) as cm:
            WAIT_CI.main(["--bad-flag", "--repo", "urpackage-org/Unrealizer"])
        self.assertEqual(cm.exception.code, 2)
        self.assertEqual(WAIT_CI.main(["not-numeric", "--repo", "urpackage-org/Unrealizer"]), 2)


if __name__ == "__main__":
    unittest.main()
