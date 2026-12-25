# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Plain-Python tests for the add-on's CLI layer (no Blender needed).

    python3 -m unittest discover blender/tests

The conversion tests run when a built CLI is found (UNREALIZER_BIN, then
target/release, then target/debug) and skip otherwise.
"""

import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "blender", "unrealizer_import"))
import cli  # noqa: E402


def built_binary():
    for path in (os.environ.get("UNREALIZER_BIN", ""),
                 os.path.join(ROOT, "target", "release", cli.binary_name()),
                 os.path.join(ROOT, "target", "debug", cli.binary_name())):
        if path and os.path.isfile(path):
            return path
    return None


def sample(*parts):
    path = os.path.join(ROOT, "test-assets", *parts)
    return path if os.path.isfile(path) else None


class ClassifyTests(unittest.TestCase):
    def test_uppercase_animation_keeps_selected_path(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(cli, "_run") as run:
            animation = Path(tmp) / "TEST_A.3D"
            animation.touch()
            animation.with_name("TEST_D.3D").touch()
            output = cli.convert("cli", str(animation), tmp)
            self.assertEqual(Path(output).name, "TEST_d.gltf")
            self.assertEqual(run.call_args.args[1], ["export-mesh3d", str(animation), "-o", output])

    def test_cache_distinguishes_same_named_packages(self):
        with tempfile.TemporaryDirectory() as tmp:
            a, b = (Path(tmp) / folder / "P.ukx" for folder in ("a", "b"))
            for asset in (None, "Hero"):
                first = cli.output_dir_for(tmp, a, asset)
                self.assertNotEqual(first, cli.output_dir_for(tmp, b, asset))
                self.assertEqual(first, cli.output_dir_for(tmp, os.path.relpath(a), asset))

    def test_static_convert_forwards_texture_paths(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(cli, "_run") as run:
            out = Path(tmp) / "Rock.gltf"
            out.touch()
            run.return_value = json.dumps({"output": str(out)})
            for pkg in ("P.usx", "P.upk"):
                result = cli.convert("cli", pkg, tmp, "static", skins=["T.utx"], search=["Textures"], game="unused")
                self.assertEqual(run.call_args.args[1], ["--json", "convert", pkg, "--to", "gltf", "-o", tmp,
                                                         "--skins", "T.utx", "--search", "Textures"])
                self.assertEqual(result, str(out))

    def test_map_wins_over_meshes(self):
        exports = [(0, "Level", "MyLevel"), (1, "StaticMesh", "Rock"), (2, "SkeletalMesh", "Guy")]
        self.assertEqual(cli.importable_assets(exports), ("map", []))

    def test_skeletal_and_vertex_meshes_listed_once_sorted(self):
        exports = [(0, "SkeletalMesh", "B"), (1, "LodMesh", "A"), (2, "SkeletalMesh", "B"), (3, "Texture", "T")]
        self.assertEqual(cli.importable_assets(exports), ("mesh", ["A", "B"]))

    def test_static_only(self):
        self.assertEqual(cli.importable_assets([(0, "StaticMesh", "Rock")]), ("static", []))

    def test_nothing_importable(self):
        self.assertEqual(cli.importable_assets([(0, "Texture", "T")]), (None, []))

    def test_split_paths(self):
        self.assertEqual(cli.split_paths(" a ; ;b"), ["a", "b"])

    def test_ue45_extensions_present(self):
        self.assertIn(".uasset", cli.PACKAGE_EXTENSIONS)
        self.assertIn(".umap", cli.PACKAGE_EXTENSIONS)

    def test_global_args_ordering(self):
        self.assertEqual(
            cli._global_args("Hero.uasset", game="/g", ue_version="4.18", usmap="/m.usmap"),
            ["--game", "/g", "--ue", "4.18", "--usmap", "/m.usmap"],
        )
        self.assertEqual(cli._global_args("Hero.uasset", ue_version=" "), [])
        self.assertEqual(cli._global_args("HumanFemaleA.ukx", game="/g", ue_version="4.18"), [])
        self.assertNotIn("--aes-key", cli._global_args("/Game/Maps/Foo.umap", game="/g"))

    def test_is_ue45_package(self):
        self.assertTrue(cli.is_ue45_package("Hero.uasset"))
        self.assertTrue(cli.is_ue45_package("MyMap.UMAP"))
        self.assertTrue(cli.is_ue45_package("/Game/Maps/CTF-Face"))
        self.assertFalse(cli.is_ue45_package("HumanFemaleA.ukx"))
        self.assertFalse(cli.is_ue45_package("GeneralStatic.usx"))

    def test_missing_binary_is_a_clear_error(self):
        old = os.environ.get("PATH", "")
        os.environ["PATH"] = ""
        try:
            with self.assertRaises(cli.UnrealizerError):
                cli.find_binary("/nonexistent/unrealizer")
        finally:
            os.environ["PATH"] = old


@unittest.skipUnless(built_binary(), "no built unrealizer CLI")
class ConvertTests(unittest.TestCase):
    def setUp(self):
        self.bin = built_binary()
        self.tmp = tempfile.mkdtemp(prefix="unrealizer-addon-test-")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _route(self, package):
        kind, meshes = cli.importable_assets(cli.list_exports(self.bin, package))
        return kind, meshes

    @unittest.skipUnless(sample("HumanFemaleA.ukx"), "sample missing")
    def test_ue2_character(self):
        package = sample("HumanFemaleA.ukx")
        kind, meshes = self._route(package)
        self.assertEqual(kind, "mesh")
        self.assertIn("MercFemaleA", meshes)
        out = cli.convert(self.bin, package, os.path.join(self.tmp, "c"), kind, "MercFemaleA")
        self.assertTrue(out.endswith("MercFemaleA.gltf") and os.path.isfile(out))

    @unittest.skipUnless(sample("ue2", "GeneralStatic.usx"), "sample missing")
    def test_ue2_static_mesh(self):
        package = sample("ue2", "GeneralStatic.usx")
        kind, _ = self._route(package)
        self.assertEqual(kind, "static")
        # A UE4/5 game_dir preference must not affect UE2 static mesh conversion.
        self.assertTrue(
            os.path.isfile(cli.convert(self.bin, package, os.path.join(self.tmp, "s"), kind, game="/nonexistent"))
        )

    @unittest.skipUnless(sample("ue4", "cooked", "CodeVein", "SK_Inner_Female1.uasset"), "sample missing")
    def test_ue4_skeletal_mesh(self):
        package = sample("ue4", "cooked", "CodeVein", "SK_Inner_Female1.uasset")
        kind, meshes = cli.importable_assets(cli.list_exports(self.bin, package, ue_version="4.18"))
        self.assertEqual(kind, "mesh")
        self.assertIn("SK_Inner_Female1", meshes)
        out = cli.convert(
            self.bin,
            package,
            os.path.join(self.tmp, "ue4"),
            kind,
            "SK_Inner_Female1",
            ue_version="4.18",
        )
        self.assertTrue(out.endswith("SK_Inner_Female1.gltf") and os.path.isfile(out))

    def test_cli_error_is_readable(self):
        bogus = os.path.join(self.tmp, "bogus.ukx")
        with open(bogus, "wb") as f:
            f.write(b"not a package")
        with self.assertRaises(cli.UnrealizerError) as ctx:
            cli.list_exports(self.bin, bogus)
        self.assertNotIn("Stack backtrace", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
