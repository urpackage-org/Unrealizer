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
            f"[GitHub Releases](https://github.com/urpackage-org/Unrealizer/releases/tag/v{ver})\n"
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

    def test_hub_check_and_bump_round_trip(self) -> None:
        from unittest import mock

        hub = self.tmpdir / "hub"
        (hub / "assets/img").mkdir(parents=True)
        (hub / "assets/img/unrealizer-browser.jpg").write_bytes(b"jpg")
        (hub / "index.html").write_text(
            '<span class="section-tag">FLAGSHIP TOOL // UNREALIZER v0.2.2</span>\n'
            '<img src="assets/img/unrealizer-browser.jpg" alt="Unrealizer 0.2.2 Browser">\n'
            '<a href="https://github.com/urpackage-org/Unrealizer/releases/tag/v0.2.2">Download v0.2.2</a>\n'
            '<a href="https://github.com/urpackage-org/Unrealizer/releases/download/v0.2.2/unrealizer-0.2.2-win.zip">zip</a>\n'
            '<a href="https://github.com/other/tool/releases/tag/v9.9.9">Other Tool v9.9.9</a>\n'
            '<p>Unrealizer v0.2.2 installers</p>\n'
            '<div aria-label="Unrealizer v0.2.2 direct downloads">\n'
            '<a href="https://github.com/urpackage-org/Unrealizer/releases/download/v0.2.2/SHA256SUMS.txt">sums</a>\n',
            encoding="utf-8",
        )
        (hub / "app.js").write_text(
            'const s = [{ src: "assets/img/unrealizer-browser.jpg", alt: "Unrealizer 0.2.2 shot" }];\n',
            encoding="utf-8",
        )
        with mock.patch.object(RELEASE_PREP.shutil, "which", return_value=None):
            self.assertEqual(RELEASE_PREP.cmd_hub_check(hub, expected="0.2.2"), 0)
            self.assertEqual(RELEASE_PREP.cmd_hub_bump(hub, "0.3.0", dry_run=True), 0)
            self.assertIn("UNREALIZER v0.2.2", (hub / "index.html").read_text(encoding="utf-8"))
            self.assertEqual(RELEASE_PREP.cmd_hub_bump(hub, "0.3.0", dry_run=False), 0)
            html_after = (hub / "index.html").read_text(encoding="utf-8")
            self.assertIn("unrealizer-0.3.0-win.zip", html_after)
            # Other repository release links must remain untouched.
            self.assertIn("other/tool/releases/tag/v9.9.9", html_after)
            self.assertIn("Unrealizer 0.3.0 shot", (hub / "app.js").read_text(encoding="utf-8"))

            # Missing image breaks hub check.
            (hub / "assets/img/unrealizer-browser.jpg").unlink()
            self.assertNotEqual(RELEASE_PREP.cmd_hub_check(hub, expected="0.3.0"), 0)

    def test_tidy_removes_only_matching_entries(self) -> None:
        fake_root = self.tmpdir / "repo"
        fake_tmp = self.tmpdir / "tmp"
        (fake_root / "scripts/__pycache__").mkdir(parents=True)
        (fake_root / "scripts/__pycache__/x.pyc").write_bytes(b"1")
        (fake_tmp / "unrealizer-stale-123").mkdir(parents=True)
        (fake_tmp / "keep-other-dir").mkdir(parents=True)
        outside = self.tmpdir / "outside"
        outside.mkdir()
        (fake_tmp / "unrealizer-link").symlink_to(outside)

        # Outside system tmp without allow_custom_tmp refuses cleanly.
        self.assertEqual(RELEASE_PREP.cmd_tidy(fake_root, REPO_ROOT, dry_run=True, allow_custom_tmp=False), 2)
        # Dry run leaves __pycache__ and temp dirs untouched.
        self.assertEqual(RELEASE_PREP.cmd_tidy(fake_root, fake_tmp, dry_run=True, min_age_secs=0), 0)
        self.assertTrue((fake_root / "scripts/__pycache__").exists())
        self.assertTrue((fake_tmp / "unrealizer-stale-123").exists())
        # Fresh temp entries survive min_age_secs=3600 while repo __pycache__ is cleaned.
        self.assertEqual(RELEASE_PREP.cmd_tidy(fake_root, fake_tmp, dry_run=False, min_age_secs=3600), 0)
        self.assertTrue((fake_tmp / "unrealizer-stale-123").exists())
        self.assertFalse((fake_root / "scripts/__pycache__").exists())
        # Actual cleanup with min_age_secs=0 removes stale dir, skips symlink & other dirs.
        self.assertEqual(RELEASE_PREP.cmd_tidy(fake_root, fake_tmp, dry_run=False, min_age_secs=0), 0)
        self.assertFalse((fake_tmp / "unrealizer-stale-123").exists())
        self.assertTrue((fake_tmp / "keep-other-dir").exists())
        self.assertTrue((fake_tmp / "unrealizer-link").is_symlink())

    def test_public_sync_fails_closed_without_scanner_or_on_symlink(self) -> None:
        from unittest import mock

        repo_dir = self.tmpdir / "repo"
        make_fixture(repo_dir, "0.2.2")
        target = self.tmpdir / "pub-out"
        with mock.patch.object(RELEASE_PREP.shutil, "which", return_value=None):
            self.assertEqual(RELEASE_PREP.cmd_public_sync(repo_dir, target, "https://example.invalid/repo.git"), 1)
        stage = self.tmpdir / "bad-stage"
        stage.mkdir()
        (stage / "link").symlink_to(self.tmpdir)
        with mock.patch.object(RELEASE_PREP.shutil, "which", return_value="/bin/true"):
            self.assertEqual(
                RELEASE_PREP.cmd_public_sync(repo_dir, target, "https://example.invalid/repo.git", source_stage=stage),
                1,
            )
            self.assertFalse(target.exists())

    def test_stage_exclusions_include_new_workflow_scripts(self) -> None:
        stage_sh = (REPO_ROOT / "scripts/stage-public-release.sh").read_text(encoding="utf-8")
        for rel in ("scripts/showcase_build.py", "scripts/showcases.json", "scripts/wait-ci.py"):
            self.assertIn(rel, RELEASE_PREP.FORBIDDEN_STAGE_PATHS)
            self.assertIn(f"--exclude='{rel}'", stage_sh)


if __name__ == "__main__":
    unittest.main()
