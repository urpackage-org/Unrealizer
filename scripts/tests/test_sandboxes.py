# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise sandbox and client scripts without launching games or Wine."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from scripts import verify_ut2004_fx_client as fx, verify_ut2004_sandbox_matrix as matrix

with patch.dict(sys.modules, PIL=Mock()):
    from scripts import parity_gate

SCRIPTS = Path(__file__).resolve().parents[1]


class SandboxTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.live = self.root / "live"
        self.system = self.live / "System"
        self.system.mkdir(parents=True)
        self.ini = self.system / "UT2004.ini"
        self.ini.write_text("[Editor.EditorEngine]\n")
        self.sb = self.root / "sandbox"

    def test_soak_only_requires_separate_marked_sandbox(self):
        (self.root / "matrix_report.json").write_text('{"cases":[]}')
        self.sb.mkdir()
        (self.live / matrix.SANDBOX_MARKER).touch()
        for path in (self.live, self.root, self.system, self.sb):
            argv = ["matrix", "--soak-only", "--ut2004", str(self.live), "--sandbox", str(path),
                    "--render-out", str(self.root)]
            with self.subTest(path=path), patch.object(sys, "argv", argv), \
                    patch.object(matrix, "run_engine_soak") as soak:
                with self.assertRaisesRegex(SystemExit, "Refusing"):
                    matrix.main()
                soak.assert_not_called()

    @unittest.skipUnless(hasattr(os, "killpg"), "Wine soak uses POSIX process groups")
    def test_soak_timeout_kills_only_server_group(self):
        def compile_probe(*args, **kwargs):
            (self.system / "UnrealizerPortProbe.u").touch()

        server = Mock(pid=4321)
        server.communicate.side_effect = subprocess.TimeoutExpired("wine", 90)
        with patch.object(subprocess, "run", side_effect=compile_probe) as run, \
                patch.object(subprocess, "Popen") as start, \
                patch.object(os, "killpg") as kill:
            start.return_value.__enter__.return_value = server
            with self.assertRaisesRegex(RuntimeError, "timed out"):
                matrix.run_engine_soak(self.live, ["Test"])
            self.assertTrue(start.call_args.kwargs["start_new_session"])
            self.assertEqual(kill.call_args.args[0], server.pid)
            start.return_value.__exit__.assert_called_once()
            self.assertEqual(run.call_count, 1)

    def test_parity_preserves_unowned_directories(self):
        self.sb.mkdir()
        notes = self.sb / "notes"
        notes.write_text("keep")
        for path in (self.sb, self.live, self.system, self.root):
            with self.subTest(path=path), patch.object(subprocess, "run") as run:
                with self.assertRaisesRegex(SystemExit, "Refusing"):
                    parity_gate.prepare_sandbox(self.live, path)
                run.assert_not_called()
                self.assertEqual(notes.read_text(), "keep")
                self.assertTrue(self.ini.is_file())
        notes.unlink()
        def make_sandbox(*args, **kwargs):
            self.sb.mkdir()
            return subprocess.CompletedProcess([], 0)

        with patch.object(subprocess, "run", side_effect=make_sandbox):
            for _ in range(2):
                parity_gate.prepare_sandbox(self.live, self.sb)
                self.assertTrue((self.sb / ".unrealizer_parity_gate").is_file())

    @unittest.skipUnless(sys.platform == "linux", "Linux client sandbox")
    def test_sandbox_executable_writes_locally(self):
        exe = self.system / "ut2004-bin"
        exe.write_text('#!/bin/sh\necho changed > "$(dirname "$(realpath "$0")")/cdkey"\n')
        exe.chmod(0o755)
        (self.system / "cdkey").write_text("original")
        (self.system / "Core.u").touch()
        subprocess.run(["bash", SCRIPTS / "make_ut2004_sandbox.sh", self.live, self.sb], check=True)
        subprocess.run([self.sb / "System/ut2004-bin"], check=True)
        self.assertEqual((self.system / "cdkey").read_text(), "original")
        self.assertEqual((self.sb / "System/cdkey").read_text(), "changed\n")
        self.assertTrue((self.sb / "System/Core.u").is_symlink())

    @unittest.skipUnless(sys.platform == "linux", "Linux Wine and Steam launcher")
    def test_shots_spares_inherited_prefix_and_existing_processes(self):
        commands = self.root / "commands"
        commands.touch()
        log = self.root / "calls"
        shell = r"""
            sleep() { :; }
            wine() { :; }
            Xvfb() { :; }
            steam() { :; }
            xdotool() { echo "Geometry: 1280x720"; }
            wineserver() { echo "stop $WINEPREFIX" >> "$HOME/calls"; }
            pgrep() { echo 9500001; if [ -f "$HOME/seen" ]; then echo 9500002; fi; touch "$HOME/seen"; }
            kill() { echo "kill $*" >> "$HOME/calls"; }
            source "$0"
        """
        for steam in ("0", "1"):
            log.write_text("")
            env = dict(os.environ, HOME=str(self.root), WINEPREFIX="shared", UNREAL2_WINE="1", UNREAL2_STEAM=steam)
            subprocess.run(["bash", "-c", shell, SCRIPTS / "unreal2_shots.sh", self.live, "map",
                            commands, self.root / "out"], env=env, check=True)
            calls = log.read_text()
            self.assertNotIn("stop shared", calls)
            self.assertNotIn("9500001", calls)
            if steam == "1":
                self.assertIn("9500002", calls)

    def run_fx(self, *args):
        argv = ["fx", "--sandbox", str(self.live), "--out", str(self.root), *args]
        with patch.object(sys, "argv", argv), patch.multiple(
            fx, MATRIX_SB=self.live, RUN_SB=self.live, WIN_SB=self.sb, build_run_sandbox=Mock(),
            build_win_sandbox=Mock(), compile_probe=Mock(), start_xvfb=Mock(return_value=(Mock(), ":99"))
        ):
            code = fx.main()
        return code, json.loads((self.root / "fx_report.json").read_text())

    def test_walk_no_space_fails(self):
        with patch.object(fx, "run_client", return_value="[UFX] NOSPACE\n[UFX] DONE\n"):
            code, report = self.run_fx("--walk")
            self.assertEqual(code, 1)
            self.assertIn("NOSPACE", str(report["bad_log_lines"]))

    def test_lineup_uses_selected_client(self):
        names = self.root / "names"
        names.write_text("Run\n")
        for folder in (self.live, self.sb):
            (folder / "ScreenShots").mkdir(parents=True)
            (folder / "ScreenShots" / folder.name).with_suffix(".png").touch()
        log = "[UFX] NOSPACE\n[UFX] STAGE\n[UFX] DONE\n"
        with patch.object(fx, "run_client", return_value=log) as linux, \
                patch.object(fx, "run_win_client", return_value=log) as win:
            for flags, folder in (([], self.live), (["--windows"], self.sb)):
                code, report = self.run_fx("--lineup", str(names), *flags)
                self.assertEqual(code, 0)
                self.assertEqual(report["screenshots"], [folder.name + ".png"])
            linux.assert_called_once()
            win.assert_called_once()
            self.assertEqual(win.call_args.args[-2:], (self.root / "lineup.mp4", "CTF-FaceClassic"))
