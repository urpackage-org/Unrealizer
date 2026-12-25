# SPDX-License-Identifier: GPL-3.0-or-later
"""Check the import operator with a stand-in for Blender's Python API."""

import importlib
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


class ImportTests(unittest.TestCase):
    def setUp(self):
        bpy = Mock()
        bpy.path.abspath.side_effect = lambda path: path
        bpy.props.FloatProperty.side_effect = lambda **kwargs: kwargs
        bpy.types = SimpleNamespace(**{n: type(n, (), {}) for n in ("AddonPreferences", "Operator", "OperatorFileListElement")})
        io = SimpleNamespace(ImportHelper=type("ImportHelper", (), {}))
        with patch.dict(sys.modules, {"bpy": bpy, "bpy.props": bpy.props, "bpy.types": bpy.types,
                                      "bpy_extras.io_utils": io}):
            self.addon = importlib.import_module("blender.unrealizer_import")
        self.op = self.addon.IMPORT_SCENE_OT_unrealizer()

    def test_scale_help_matches_export_units(self):
        scale = type(self.op).__annotations__["scale"]
        self.assertEqual(scale["default"], 1.0)
        readme = (Path(__file__).resolve().parents[1] / "README.md").read_text()
        for help_text in (scale["description"], next(line for line in readme.splitlines() if "**Scale**" in line)):
            self.assertIn("metres", help_text)
            self.assertNotIn("0.02", help_text)

    def test_static_collision_hidden(self):
        a, op, ctx = self.addon, self.op, Mock()
        op.pack_images, op.bone_heuristic = False, "BLENDER"
        a.bpy.data.collections.new.return_value.name = "Stone_Wall"
        ctx.view_layer.layer_collection.children = {"Stone_Wall": Mock()}
        a.bpy.data.images = []
        a.cli.convert = Mock(return_value="Stone_Wall.gltf")
        for kind in ("static", "map"):
            a._cached_assets = Mock(return_value=(kind, []))
            a.bpy.data.objects = []
            mesh, hull = [Mock(hide_viewport=False, hide_render=False) for _ in range(2)]
            mesh.name, hull.name = "Stone Wall", "UCX_Stone Wall_01"

            def import_scene(**kwargs):
                a.bpy.data.objects.extend([mesh, hull])
                return {"FINISHED"}

            a.bpy.ops.import_scene.gltf.side_effect = import_scene
            names = op._import_package(ctx, "cli", "Test.upk", "", [], [], [], {}, [])
            self.assertEqual(list(names), ["Stone_Wall"])
            self.assertFalse(mesh.hide_viewport or mesh.hide_render)
            self.assertEqual((hull.hide_viewport, hull.hide_render), (kind == "static",) * 2)

    def test_all_meshes_continues_after_errors(self):
        a, op = self.addon, self.op
        with tempfile.TemporaryDirectory() as tmp:
            op.__dict__.update(files=[], filepath=str(Path(tmp) / "P.ukx"), skins="", search="", anims="",
                               asset=a.ASSET_ALL, report=Mock(), _import_gltf=Mock(side_effect=lambda ctx, path: path))
            prefs = SimpleNamespace(binary="", cache_dir=tmp, search_dirs="", game_dir="", ue_version="", usmap="", aes_key="")
            a._prefs = Mock(return_value=prefs)
            a._cached_assets = Mock(return_value=("mesh", ["A", "B", "C"]))
            a.cli.find_binary = Mock(return_value="cli")
            for error in (a.cli.UnrealizerError("bad"), subprocess.TimeoutExpired("cli", 120)):
                a.cli.convert = Mock(side_effect=["A", error, "C"])
                self.assertEqual(op.execute(Mock()), {"FINISHED"})
                summary = op.report.call_args.args[1]
                self.assertIn("Imported A, C", summary)
                self.assertIn("P.ukx:B", summary)
