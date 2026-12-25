# SPDX-License-Identifier: GPL-3.0-or-later
"""Sweep checks using temporary sources and synthetic batch reports."""

import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

from scripts import sweep


class SweepTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "out"

    def test_windows_batch_paths(self):
        outputs = ["Pkg/textures/Skin.png", "Pkg/sounds/Hit.ogg", "Pkg/map/map.json",
                   "Pkg/map/textures/Sky.png", "Pkg/meshes/Hero/Hero.gltf", "Pkg/static-meshes/Rock.gltf"]
        sound = self.root / outputs[1]
        sound.parent.mkdir(parents=True)
        sound.write_bytes(b"OggS")

        def check(sep):
            pkg = [{"path": "Pkg.u", "outputs": [s.replace("/", sep) for s in outputs]}]
            return sweep.output_checks(self.root, pkg), sweep.mesh_checks(self.root, pkg)

        with patch.object(sweep, "HAS_PIL", False), patch.object(sweep, "gltf_check", side_effect=str), \
                patch.object(sweep, "map_summary", side_effect=lambda pkg, path: str(path)):
            expected = check("/")
            self.assertEqual(check("\\"), expected)
            (tex, snd, maps, items), meshes = expected
            self.assertEqual((tex["total"], snd["total"], len(maps), len(items), len(meshes)), (1, 1, 1, 3, 2))
            self.assertEqual(items["Pkg.u", "sounds", "hit"], ("pass", ""))

    def test_wav_declared_size_must_fit(self):
        path = self.root / "sound.wav"
        header = struct.pack("<4sI8sIHHIIHH4sI", b"RIFF", 16036, b"WAVEfmt ", 16, 1, 1,
                             8000, 16000, 2, 16, b"data", 16000)
        for size in (0, 15999, 16000):
            path.write_bytes(header + bytes(size))
            self.assertEqual(sweep.wav_problem(path), None if size == 16000 else "truncated")

    def run_source(self, source):
        args = sweep.build_parser().parse_args(["all", "--out", str(self.out), "--resume", "--no-scripts",
                                                 "--no-render", "--jobs", "1"])
        args.standalone, args.profile = True, "ut99"
        runner = sweep.Sweep(args)

        def batch(cmd, timeout):
            dest = Path(cmd[cmd.index("-o") + 1])
            dest.mkdir(parents=True, exist_ok=True)
            (dest / "batch-report.json").write_text(json.dumps({"tool_version": Path(cmd[2]).name, "packages": []}))
            return 0, "", 0.1

        with patch.object(runner, "run", side_effect=batch) as run:
            result = runner.run_source(source, "ut99")
        self.assertNotIn("error", result)
        return result, run.call_count

    def test_loose_music_fails_strict_report(self):
        game = self.root / "game"
        (game / "Music").mkdir(parents=True)
        (game / "Music/Bad.ogg").write_bytes(b"bad")
        result, _ = self.run_source(game)
        self.assertEqual(result["ledger"]["music"], {"fail": 1})
        self.assertEqual(sweep.evaluate(result)["verdict"], "FAIL")
        self.assertEqual(sweep.main(["report", str(self.out), "--strict"]), 1)

    def test_resume_tracks_source_per_id(self):
        a, b = self.root / "a", self.root / "b"
        a.mkdir()
        b.mkdir()
        self.assertEqual(self.run_source(a)[1], 1)
        self.assertEqual(self.run_source(a)[1], 0)
        (self.out / "work/ut99/source.path").unlink()  # a sweep from before the marker
        self.assertEqual(self.run_source(a)[1], 0)
        stale = self.out / "extracted/ut99/stale"
        stale.parent.mkdir(parents=True)
        stale.touch()
        result, calls = self.run_source(b)
        self.assertEqual(calls, 1)
        self.assertEqual(result["tool_version"], "b")
        self.assertFalse(stale.exists())
        (self.out / "results/ut99.json").unlink()  # interrupted after the batch
        self.assertEqual(self.run_source(a)[1], 1)

    def test_download_rejects_paths(self):
        with patch.object(sweep.urllib.request, "urlopen") as request:
            for name in ("../escape", "a/b", r"..\escape", "C:escape", ".", "..", "", str(self.root / "escape")):
                with self.subTest(name=name):
                    item = {"file": name, "sha1": None, "urls": ["https://example.invalid/"]}
                    self.assertEqual(sweep.download(item, self.out), "FAILED")
                    request.assert_not_called()

    def test_install_drive_paths(self):
        for path in (r"C:\Games\UT2004", "D:/Steam Games/UT2004", "/games/UT2004"):
            line = f"Unreal Tournament 2004 at {path}: installable"
            with patch.object(sweep, "run_cmd", return_value=(0, line, 0)):
                self.assertEqual(sweep.installed_games(["cli"])["ut2004"], Path(path))
