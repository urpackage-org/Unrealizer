# SPDX-License-Identifier: GPL-3.0-or-later
"""Drive offline audit scripts with fake importers and converters."""

import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from scripts import u2_blender_audit_all as audit


class BlenderChecks(unittest.TestCase):
    def test_failed_audit_cannot_reuse_old_measurements(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "Test"
            folder.mkdir()
            report = folder / "audit.json"
            report.write_text(json.dumps(dict(weights=dict(mean_weight_diff=0.123, vertices_over_0_2=0,
                                                            port_vertices_without_orig_match=0),
                                              clips={}, joint_rotate={}, orig_only_bones=[], port_only_bones=[])))
            (folder / "audit.md").touch()
            with patch.object(sys, "argv", ["audit", "--out", tmp, "--ut2004", tmp]), \
                    patch.object(audit.pr, "UNREAL2", {"TestSB": {"source": "test", "asset": None}}), \
                    patch.object(audit, "slots_json"), patch.object(audit, "gltf", return_value=folder / "x.gltf"), \
                    patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "boom")):
                self.assertEqual(audit.main(), 1)
            self.assertFalse(report.exists())
            self.assertFalse((folder / "audit.md").exists())
            summary = (Path(tmp) / "SUMMARY.md").read_text()
            self.assertIn("blender failed", summary)
            self.assertNotIn("0.123", summary)

    def test_action_sets_must_match(self):
        bpy = Mock()
        arm = Mock(type="ARMATURE", pose=Mock(bones=[]))
        mesh = Mock(type="MESH", data=Mock(vertices=[]))
        mesh.find_armature.return_value = arm
        mesh.evaluated_get.return_value.to_mesh.return_value = mesh.data
        scene = bpy.context.scene
        scene.objects = [arm, mesh]
        scene.render.fps, scene.render.fps_base = 30, 1
        script = Path(audit.HERE) / "blender-fbx-anim-check.py"
        action = SimpleNamespace(name="Run", slots=[], frame_range=(0, 2))
        with tempfile.TemporaryDirectory() as tmp, patch.dict(sys.modules, bpy=bpy, mathutils=Mock()), \
                patch.object(sys, "argv", ["check", "--", "a.fbx", "a.gltf", str(Path(tmp) / "out.json")]):
            for fbx, gltf in (([action], []), ([], [action]), ([action], [action]), ([], [])):
                bpy.ops.import_scene.fbx.side_effect = lambda **kw: setattr(bpy.data, "actions", fbx)
                bpy.ops.import_scene.gltf.side_effect = lambda **kw: setattr(bpy.data, "actions", gltf)
                with self.subTest(fbx=fbx, gltf=gltf), self.assertRaises(SystemExit) as result:
                    runpy.run_path(str(script), run_name="__main__")
                self.assertEqual(result.exception.code, int(fbx != gltf))
