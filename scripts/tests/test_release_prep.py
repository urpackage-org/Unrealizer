#!/usr/bin/env python3
"""Tests for scripts/release-prep.py."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = REPO_ROOT / "scripts/release-prep.py"


def load_module():
    spec = importlib.util.spec_from_file_location("release_prep", SCRIPT_PATH)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules["release_prep"] = mod
    spec.loader.exec_module(mod)
    return mod


RELEASE_PREP = load_module()


def make_fixture(root: Path, ver: str = "0.2.1") -> None:
    maj, min_, pat = ver.split(".")
    (root / "blender/unrealizer_import").mkdir(parents=True, exist_ok=True)
    (root / "docs/assets").mkdir(parents=True, exist_ok=True)

    (root / "Cargo.toml").write_text(
        f'[workspace]\nresolver = "2"\n\n[workspace.package]\nversion = "{ver}"\nedition = "2021"\n',
        encoding="utf-8",
    )
    (root / "Cargo.lock").write_text(
        "\n".join(
            [
                "version = 4",
                "",
                "[[package]]",
                'name = "serde"',
                'version = "1.0.0"',
                "",
                "[[package]]",
                'name = "unrealizer-cli"',
                f'version = "{ver}"',
                "",
                "[[package]]",
                'name = "unrealizer-core"',
                f'version = "{ver}"',
                "",
                "[[package]]",
                'name = "unrealizer-print"',
                f'version = "{ver}"',
                "",
                "[[package]]",
                'name = "unrealizer-viewer"',
                f'version = "{ver}"',
                "",
            ]
        ),
        encoding="utf-8",
    )
    (root / "README.md").write_text(
        (
            f'<img src="https://img.shields.io/badge/release-v{ver}-FFB61C?style=for-the-badge" alt="Release v{ver}">\n'
            f"[GitHub Releases](https://github.com/urpackage/Unrealizer/releases/tag/v{ver})\n"
        ),
        encoding="utf-8",
    )
    (root / "blender/unrealizer_import/blender_manifest.toml").write_text(
        f'id = "unrealizer_import"\nversion = "{ver}"\nname = "Unrealizer Importer"\n',
        encoding="utf-8",
    )
    (root / "blender/unrealizer_import/__init__.py").write_text(
        f'bl_info = {{\n    "name": "Unrealizer Importer",\n    "version": ({maj}, {min_}, {pat}),\n}}\n',
        encoding="utf-8",
    )
    (root / "docs/assets/unrealizer-banner.svg").write_text(
        f'<svg><text x="1182" y="42">v{ver} // GPL-3.0</text></svg>\n',
        encoding="utf-8",
    )


class ReleasePrepTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmpdir = Path(tempfile.mkdtemp(prefix="unrealizer-release-prep-"))

    def tearDown(self) -> None:
        shutil.rmtree(self.tmpdir, ignore_errors=True)

    def test_semver_validation(self) -> None:
        self.assertEqual(RELEASE_PREP.parse_semver("0.2.1"), (0, 2, 1))
        self.assertEqual(RELEASE_PREP.parse_semver("1.10.0"), (1, 10, 0))
        for bad in ("v0.2.1", "0.2", "01.2.3", "1.2.3-rc1", "abc", ""):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    RELEASE_PREP.parse_semver(bad)

    def test_check_passes_on_synced_fixture(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        rc = RELEASE_PREP.main(["check", "--root", str(self.tmpdir)])
        self.assertEqual(rc, 0)

    def test_check_fails_when_one_file_drifts(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        manifest = self.tmpdir / "blender/unrealizer_import/blender_manifest.toml"
        manifest.write_text(manifest.read_text(encoding="utf-8").replace("0.2.1", "0.2.0"), encoding="utf-8")
        rc = RELEASE_PREP.main(["check", "--root", str(self.tmpdir)])
        self.assertNotEqual(rc, 0)

    def test_check_fails_when_cargo_lock_crate_drifts(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        lock = self.tmpdir / "Cargo.lock"
        lock.write_text(
            lock.read_text(encoding="utf-8").replace('name = "unrealizer-viewer"\nversion = "0.2.1"', 'name = "unrealizer-viewer"\nversion = "0.2.0"'),
            encoding="utf-8",
        )
        rc = RELEASE_PREP.main(["check", "--root", str(self.tmpdir)])
        self.assertNotEqual(rc, 0)

    def test_bump_dry_run_leaves_files_unchanged(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        before = {
            p.relative_to(self.tmpdir): p.read_text(encoding="utf-8")
            for p in self.tmpdir.rglob("*")
            if p.is_file()
        }
        rc = RELEASE_PREP.main(["bump", "--root", str(self.tmpdir), "0.3.0", "--dry-run"])
        self.assertEqual(rc, 0)
        after = {
            p.relative_to(self.tmpdir): p.read_text(encoding="utf-8")
            for p in self.tmpdir.rglob("*")
            if p.is_file()
        }
        self.assertEqual(before, after)

    def test_bump_skip_cargo_updates_all_five_source_files(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        rc = RELEASE_PREP.main(["bump", "--root", str(self.tmpdir), "0.3.0", "--skip-cargo"])
        self.assertEqual(rc, 0)
        self.assertIn('version = "0.3.0"', (self.tmpdir / "Cargo.toml").read_text(encoding="utf-8"))
        readme = (self.tmpdir / "README.md").read_text(encoding="utf-8")
        self.assertIn("release-v0.3.0-FFB61C", readme)
        self.assertIn('alt="Release v0.3.0"', readme)
        self.assertIn("releases/tag/v0.3.0", readme)
        self.assertIn(
            'version = "0.3.0"',
            (self.tmpdir / "blender/unrealizer_import/blender_manifest.toml").read_text(encoding="utf-8"),
        )
        self.assertIn(
            '"version": (0, 3, 0)',
            (self.tmpdir / "blender/unrealizer_import/__init__.py").read_text(encoding="utf-8"),
        )
        self.assertIn(
            ">v0.3.0 // GPL-3.0<",
            (self.tmpdir / "docs/assets/unrealizer-banner.svg").read_text(encoding="utf-8"),
        )

    def test_check_real_workspace(self) -> None:
        rc = RELEASE_PREP.main(["check", "--root", str(REPO_ROOT)])
        self.assertEqual(rc, 0)

    def test_bump_bad_semver_returns_2_without_writes(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        rc = RELEASE_PREP.main(["bump", "--root", str(self.tmpdir), "v0.3.0", "--skip-cargo"])
        self.assertEqual(rc, 2)
        self.assertIn('version = "0.2.1"', (self.tmpdir / "Cargo.toml").read_text(encoding="utf-8"))

    def test_bump_missing_pattern_returns_1_without_partial_writes(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        (self.tmpdir / "docs/assets/unrealizer-banner.svg").write_text("<svg/>", encoding="utf-8")
        rc = RELEASE_PREP.main(["bump", "--root", str(self.tmpdir), "0.3.0", "--skip-cargo"])
        self.assertEqual(rc, 1)
        # Earlier targets must remain untouched when a later target fails validation.
        self.assertIn('version = "0.2.1"', (self.tmpdir / "Cargo.toml").read_text(encoding="utf-8"))

    def test_cargo_toml_ignores_other_sections_and_readme_catches_extra_tag(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        cargo = self.tmpdir / "Cargo.toml"
        cargo.write_text(
            cargo.read_text(encoding="utf-8") + '\n[workspace.dependencies]\nfoo = "9.9.9"\nversion = "9.9.9"\n',
            encoding="utf-8",
        )
        self.assertEqual(RELEASE_PREP.main(["bump", "--root", str(self.tmpdir), "0.3.0", "--skip-cargo"]), 0)
        self.assertIn('version = "9.9.9"', cargo.read_text(encoding="utf-8"))
        readme = self.tmpdir / "README.md"
        readme.write_text(
            readme.read_text(encoding="utf-8") + "\nold: releases/tag/v0.2.0\n",
            encoding="utf-8",
        )
        self.assertNotEqual(RELEASE_PREP.main(["check", "--root", str(self.tmpdir)]), 0)

    def test_stage_blocks_inside_repo_root_and_resolves_relative_target(self) -> None:
        make_fixture(self.tmpdir, "0.2.1")
        self.assertEqual(
            RELEASE_PREP.main(["stage", "--root", str(self.tmpdir), str(self.tmpdir / "staged")]),
            2,
        )


if __name__ == "__main__":
    unittest.main()
