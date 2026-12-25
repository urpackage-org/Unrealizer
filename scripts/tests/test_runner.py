# SPDX-License-Identifier: GPL-3.0-or-later
"""Regression checks for test-all, without game installs or build tools."""

import contextlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from scripts import test_all as runner


class RunnerTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.ctx = runner.Ctx(SimpleNamespace(work=tmp.name, jobs=1, full_sweep=True, fuzz_deep_secs=1),
                              self.root, {})

    def test_prune_only_timestamped_runs(self):
        notes = self.root / "000-notes"
        notes.mkdir()
        (notes / "keep").touch()
        for i in range(21):
            (self.root / f"20260101-{i:06d}").mkdir()
        runner.prune_runs(self.root, 20)
        self.assertTrue((notes / "keep").exists())
        self.assertFalse((self.root / "20260101-000000").exists())
        self.assertTrue((self.root / "20260101-000001").exists())

    def sweep_result(self, sources, rows=()):
        (self.root / "summary.json").write_text(json.dumps({"sources": sources}))
        (self.root / "assets.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows))
        with patch.object(runner, "run", return_value=0):
            return runner.sweep_result(self.ctx, "sweep", self.root, 0)

    def test_sweep_preserves_source_and_package_failures(self):
        row = {"game": "ut99", "source": "one", "package": "A/P.utx", "class": "texture", "object": "Skin"}
        rows = [row | {"status": "fail", "reason": "broken"},
                row | {"status": "pass", "package": "B/P.utx"},
                row | {"status": "pass", "source": "two"},
                row | {"status": "pass", "package": r"A\P.utx"}]
        for order in (rows, reversed(rows)):
            result = self.sweep_result([{"id": "one", "verdict": "PASS"}], order)
            self.assertEqual(result.status, "fail")
            self.assertEqual(result.metrics, {"fail": 1, "pass": 2})
            self.assertIn("broken", result.failures[0])

    def test_sweep_checks_source_verdicts_without_assets(self):
        for verdict in ("FAIL", "NOT FINISHED", "NOT RUN", None, "PASS", "PASS (warnings)"):
            with self.subTest(verdict=verdict):
                sources = [{"id": "test", "verdict": verdict}] if verdict else []
                result = self.sweep_result(sources)
                self.assertEqual(result.status, "pass" if verdict and verdict.startswith("PASS") else "fail")
                self.assertEqual(bool(result.failures), result.status == "fail")

    def test_full_sweep_includes_environment_roots(self):
        game = self.root / "game"
        game.mkdir()
        other = self.root / "other"
        other.mkdir()

        def fake_run(cmd, log):
            if "all" in cmd:
                path = Path(cmd[cmd.index("--sources") + 1])
                self.assertEqual(json.loads(path.read_text()), {"ut99": str(game)})
                out = Path(cmd[cmd.index("--out") + 1])
                out.mkdir()
                (out / "summary.json").write_text('{"sources":[{"id":"ut99","verdict":"PASS"}]}')
            return 0

        with patch.dict(os.environ, UNREALIZER_GAMES=f"ut99={game}"), patch.object(runner, "steam_roots", return_value=[]), \
                patch.object(self.ctx, "cli", return_value="cli"), patch.object(runner, "run", side_effect=fake_run):
            self.assertEqual(runner.step_sweep(self.ctx).status, "pass")
            self.assertEqual(runner.sweep_result(self.ctx, "sweep", self.root / "sweep", 0, ["missing"]).status, "fail")
            self.ctx.args.sample = 1
            with patch.object(runner, "hash_sources", return_value="same"):
                inputs = runner.games_inputs(self.ctx)
                with patch.object(self.ctx, "games", return_value={"ut99": other}):
                    self.assertNotEqual(inputs, runner.games_inputs(self.ctx))
            with patch.object(self.ctx, "games", return_value={"..": game}):
                self.assertEqual(runner.step_sweep(self.ctx).status, "fail")

    def test_cached_recipe_keeps_validation_failures(self):
        recipes = self.root / "docs/recipes/examples"
        recipes.mkdir(parents=True)
        (recipes / "test.recipe.json").write_text("{}")
        model = self.root / "recipes/test/bad.gltf"

        def fake_run(cmd, log, **kwargs):
            if cmd[0] == "cli":
                model.parent.mkdir(parents=True)
                model.touch()
            elif cmd[0] == "validator":
                report = [{"file": str(model), "errors": 1, "messages": ["invalid"]}]
                Path(cmd[cmd.index("--json") + 1]).write_text(json.dumps(report))
            else:
                self.assertEqual(cmd[0], "blender")
                return 1
            return 0

        with patch.multiple(runner, ROOT=self.root, git=lambda *a: "", hash_sources=lambda paths: "same",
                            run=fake_run, blender_bin=lambda: "blender", gltf_validator=lambda: ["validator"]), \
                patch.object(runner.Ctx, "games", return_value={"g": self.root / "game"}), \
                patch.object(runner.Ctx, "cli", return_value="cli"), contextlib.redirect_stdout(io.StringIO()):
            for cached in (False, True):
                code = runner.main(["local", "--only", "recipes,gltf-validate,blender", "--strict", "--work", str(self.root)])
                self.assertEqual(code, 1)
                steps = json.loads((self.root / "last.json").read_text())["steps"]
                self.assertEqual(bool(steps["recipes"].get("cached")), cached)
                for name in ("gltf-validate", "blender"):
                    self.assertEqual(steps[name]["status"], "fail")
                    self.assertTrue(steps[name]["failures"])
            model.unlink()
            self.assertEqual(runner.main(["local", "--only", "gltf-validate,blender", "--strict", "--work", str(self.root)]), 0)

    def test_fuzz_runs_manifest_targets(self):
        manifest = (runner.ROOT / "fuzz/Cargo.toml").read_text()
        expected = set(re.findall(r'\[\[bin\]\]\s+name = "([^"]+)"', manifest))
        assets = self.root / "seeds"
        with patch.multiple(runner, WINDOWS=False, which=lambda name: name, test_assets_root=lambda: assets), \
                patch.object(subprocess, "run", return_value=SimpleNamespace(returncode=0)), \
                patch.object(runner, "run", return_value=0) as run:
            result = runner.step_fuzz(self.ctx)
        commands = [call.args[0] for call in run.call_args_list]
        self.assertEqual({cmd[6] for cmd in commands}, expected)
        self.assertEqual([cmd[6] for cmd in commands if str(assets) in cmd], ["fuzz_package"])
        self.assertIn(f"{len(expected)} targets", result.summary)

    @unittest.skipIf(os.name == "nt", "The overlay uses POSIX symlinks")
    def test_overlay_excludes_recipe_outputs(self):
        live = self.root / "live"
        overlay = self.root / "overlay"
        for path in ("GoldCorruptMerc/Classes/GoldCorruptMerc.uc", "System/GoldCorruptMerc.u",
                     "System/GoldCorruptMerc.upl", "System/Core.u"):
            (live / path).parent.mkdir(parents=True, exist_ok=True)
            (live / path).write_text("original")
        runner.ut2004_overlay(live, overlay)
        self.assertFalse((overlay / "GoldCorruptMerc").exists())
        self.assertEqual([p.name for p in (overlay / "System").iterdir()], ["Core.u"])

    def test_silent_child_timeout(self):
        log = self.root / "log"
        code = runner.run([sys.executable, "-c", "import time; time.sleep(2)"], log, timeout=0.1)
        self.assertEqual(code, 124)
        self.assertIn("killed after", log.read_text())
