#!/usr/bin/env python3
"""Unit tests for `scripts/sweep.py`, using a stub `unrealizer` (no game files, no GPU).

The stub treats each fake package file as JSON describing what batch should report
for it, and decides render/script results from the asset or package name.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zipfile

REPO_ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("sweep", REPO_ROOT / "scripts/sweep.py")
assert spec and spec.loader
sweep = importlib.util.module_from_spec(spec)
sys.modules["sweep"] = sweep
spec.loader.exec_module(sweep)

STUB = r'''
import json, os, sys, time
from pathlib import Path
from PIL import Image

args = sys.argv[1:]
with open(os.environ["STUB_LOG"], "a") as f:
    f.write(json.dumps(args) + "\n")
cmd = args[0]

def opt(name, default=None):
    return args[args.index(name) + 1] if name in args else default

def wav(path, frames):
    data = b"\0\0" * frames
    fmt = struct.pack("<HHIIHH", 1, 1, 22050, 44100, 2, 16)
    body = b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data)) + data
    Path(path).write_bytes(b"RIFF" + struct.pack("<I", len(body)) + body)

import struct
if cmd == "scan":
    print("  Packages by game: Unreal Tournament 2004 (3)")
elif cmd == "games":
    pass
elif cmd == "batch":
    src, out = Path(args[1]), Path(opt("-o"))
    out.mkdir(parents=True, exist_ok=True)
    files = [src] if src.is_file() else sorted(p for p in src.rglob("*") if p.is_file())
    pkgs = []
    for f in files:
        if f.suffix.lower() not in (".u", ".utx", ".usx", ".ut2", ".ukx"):
            continue
        rel = f.name if src.is_file() else f.relative_to(src).as_posix()
        spec = json.loads(f.read_text() or "{}")
        outputs = []
        for o, kind in spec.get("outputs", {}).items():
            p = out / rel / o
            p.parent.mkdir(parents=True, exist_ok=True)
            if kind == "solid":
                Image.new("RGBA", (8, 8), (10, 20, 30, 255)).save(p)
            elif kind == "texture":
                im = Image.new("RGBA", (8, 8), (10, 20, 30, 255)); im.putpixel((1, 1), (200, 0, 0, 255)); im.save(p)
            elif kind == "wav":
                wav(p, 100)
            elif kind == "emptywav":
                wav(p, 0)
            elif kind == "mapjson":
                p.write_text(json.dumps({"textures_resolved": 3, "textures_unresolved": ["Gone.Tex"]}))
            outputs.append(f"{rel}/{o}")
        pkgs.append({"path": rel, "status": spec.get("status", "converted"), "engine": "UE2 v128/29",
                     "notes": spec.get("notes", []), "contents": spec.get("contents", {}), "outputs": outputs})
    report = {"tool_version": "0.0-stub", "summary": {"packages": len(pkgs)}, "packages": pkgs}
    (out / "batch-report.json").write_text(json.dumps(report))
    print(f"Converted {len(pkgs)} package(s)")
elif cmd == "script":
    pkg = Path(args[2])
    if "Broken" in pkg.name:
        print(f"Error: {pkg} export 12 has a bad class table", file=sys.stderr); sys.exit(1)
    n = 3 if pkg.suffix.lower() == ".u" else 0
    print(f"{pkg.stem}: {n} classes with source -> {opt('-o')}")
elif cmd == "render":
    png, asset = opt("-o"), opt("--asset", "")
    if asset == "Hang":
        time.sleep(30)
    if asset == "Crash":
        print("thread 'main' (1) panicked at /x/wgpu/buffer.rs:683:36:\nbuffer slice can not be empty\n"
              "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace", file=sys.stderr)
        sys.exit(101)
    im = Image.new("RGBA", (40, 40), (0, 0, 0, 0))
    if "--map" in args:
        im = Image.new("RGBA", (40, 40), (90, 90, 120, 255))
    elif asset == "White":
        im.paste((250, 250, 250, 255), (0, 0, 40, 20))
    elif asset != "Blank":
        im.paste((120, 60, 30, 255), (0, 0, 40, 20))
    im.save(png)
    print(f"Wrote {png}")
elif cmd == "unpack":
    dest = Path(opt("-o"))
    (dest / "Textures").mkdir(parents=True, exist_ok=True)
    (dest / "Textures" / "FromUmod.utx").write_text(json.dumps({"outputs": {"textures/A.png": "texture"}}))
else:
    sys.exit(f"stub: unknown command {cmd}")
'''


def write(p: Path, text: str = "") -> Path:
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text)
    return p


def make_game(root: Path) -> Path:
    write(root / "System/UT2004.ini")
    write(root / "Animations/HumanMaleA.ukx", "{}")
    write(root / "Textures/Stock.utx", "{}")
    write(root / "Textures/Other.utx", "{}")
    write(root / "maps/DM-Stock.ut2", "{}")  # stock UT2004 uses a lowercase maps folder
    return root


def make_mod(root: Path) -> Path:
    j = json.dumps
    write(root / "Maps/DM-Mod.ut2", j({"contents": {"maps": ["myLevel"], "static_meshes": ["Rock"]},
                                       "outputs": {"map/map.json": "mapjson"}}))
    write(root / "StaticMeshes/ModMeshes.usx", j({"contents": {"static_meshes": ["Good", "White"]}}))
    write(root / "System/Mod.u", j({"contents": {"skeletal_meshes": ["Hero", "Crash", "Hang", "Blank"]},
                                    "outputs": {"sounds/Hit.wav": "wav", "sounds/Silent.wav": "emptywav"}}))
    write(root / "System/Broken.u", j({}))
    write(root / "Textures/Stock.utx", j({"outputs": {"textures/Flat.png": "solid", "textures/Ok.png": "texture"}}))
    write(root / "Help/readme.txt", "hi")
    return root


@unittest.skipUnless(sweep.HAS_PIL, "Pillow not installed")
class RunTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.stub = write(self.root / "bin/unrealizer", f"#!{sys.executable}\n{STUB}")
        self.stub.chmod(0o755)
        self.log = self.root / "stub.log"
        os.environ["STUB_LOG"] = str(self.log)
        self.game = make_game(self.root / "UT2004")
        self.mod = make_mod(self.root / "MyMod")
        self.out = self.root / "out"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def sweep(self, *args: str) -> int:
        with contextlib.redirect_stdout(io.StringIO()):
            return sweep.main(list(args))

    def run_mod(self, *extra: str) -> dict:
        self.sweep("run", str(self.mod), "--out", str(self.out), "--cli", str(self.stub),
                   "--game-root", str(self.game), "--timeout", "2", "--jobs", "4", *extra)
        return json.loads((self.out / "results/MyMod.json").read_text())

    def calls(self, cmd: str) -> list[list[str]]:
        return [a for a in map(json.loads, self.log.read_text().splitlines()) if a[0] == cmd]

    def test_run_records_every_check(self) -> None:
        r = self.run_mod()
        self.assertTrue(r["finished"])
        self.assertEqual((r["profile"], r["kind"]), ("ut2004", "mod"))
        by = {(x["kind"], x["asset"]): x for x in r["renders"]}
        self.assertIn("panic: buffer slice can not be empty", sweep.error_line(by["mesh", "Crash"]["error"]))
        self.assertEqual(by["mesh", "Hang"]["rc"], "timeout")
        self.assertEqual(by["mesh", "Blank"]["coverage"], 0.0)
        self.assertGreater(by["static", "White"]["white"], 0.9)
        self.assertGreater(by["mesh", "Hero"]["coverage"], 0.4)
        self.assertIn(("map-inside", None), by)  # UT2004 has a stand-in character
        scripts = {Path(s["path"]).name: s["rc"] for s in r["scripts"]}
        self.assertEqual(scripts, {"Mod.u": 0, "Broken.u": 1})
        self.assertEqual((r["textures"]["total"], r["textures"]["solid_color"]), (2, 1))
        self.assertEqual((r["sounds"]["total"], r["sounds"]["empty"]), (2, 1))
        self.assertEqual(r["maps"][0]["unresolved_pkgs"], ["Gone"])
        # batch searched the mod's folders and the stock folders (lowercase maps too)
        batch = self.calls("batch")[0]
        search = {batch[i + 1] for i, a in enumerate(batch) if a == "--search"}
        self.assertIn(str(self.mod / "System"), search)
        self.assertIn(str(self.game / "maps"), search)
        # renders read the mod through the overlay; the stand-in comes from the game
        renders = self.calls("render")
        hero = next(a for a in renders if "Hero" in a)
        self.assertIn("/overlay/MyMod/System/Mod.u", hero[1])
        inside = next(a for a in renders if "--map" in a)
        self.assertEqual(inside[1], str(self.game / "Animations/HumanMaleA.ukx"))
        self.assertFalse((self.out / "overlay/MyMod").exists())  # removed after the source

    def test_resume_skips_finished_units(self) -> None:
        self.run_mod()
        n = {c: len(self.calls(c)) for c in ("batch", "render", "script")}
        self.run_mod("--resume")  # finished source: nothing runs
        self.assertEqual({c: len(self.calls(c)) for c in n}, n)
        (self.out / "results/MyMod.json").unlink()  # interrupted source: finished units are kept
        r = self.run_mod("--resume")
        self.assertTrue(r["finished"])
        self.assertEqual({c: len(self.calls(c)) for c in n}, n)
        self.assertEqual(len(r["renders"]), 9)
        self.run_mod()  # without --resume everything runs again
        self.assertEqual(len(self.calls("batch")), 2)

    def test_report_verdicts_and_grouping(self) -> None:
        self.run_mod()
        clean = make_game(self.root / "Clean")  # an install source passes cleanly
        (clean / "Textures/Stock.utx").write_text(json.dumps({"outputs": {"textures/Ok.png": "texture"}}))
        self.sweep("run", str(clean), "--out", str(self.out), "--cli", str(self.stub), "--timeout", "2")
        self.assertEqual(self.sweep("report", str(self.out), "--strict"), 1)
        summary = json.loads((self.out / "summary.json").read_text())
        verdicts = {s["id"]: s["verdict"] for s in summary["sources"]}
        self.assertEqual(verdicts, {"MyMod": "FAIL", "Clean": "PASS"})
        groups = {(g["category"], g["signature"]): g["count"] for g in summary["failure_groups"]}
        self.assertEqual(groups[("render-error", "panic: buffer slice can not be empty")], 1)
        self.assertIn(("render-timeout", "timed out after <n>s"), groups)
        self.assertIn(("render-blank", "blank image"), groups)
        self.assertIn(("sound-bad", "bad wav"), groups)
        self.assertTrue(any(c == "script-error" and "<path>" in s for c, s in groups))
        md = (self.out / "REPORT.md").read_text()
        self.assertIn("| MyMod | ut2004 | mod | FAIL |", md)
        self.assertIn("## Failures by category", md)
        self.assertTrue((self.out / "report-sheets/MyMod-flagged.png").exists())
        self.assertEqual(self.sweep("sheets", str(self.out)), 0)
        self.assertTrue((self.out / "sheets/mesh-01.png").exists())

    def test_archive_source_with_backslashes_and_nested_umod(self) -> None:
        arc = self.root / "dl/Cool Mod.zip"
        arc.parent.mkdir()
        with zipfile.ZipFile(arc, "w") as z:
            z.writestr("Maps\\DM-Zip.ut2", json.dumps({"contents": {"maps": ["myLevel"]}}))
            z.writestr("Extra/Pack.umod", "umod bytes")
        self.sweep("run", str(arc), "--out", str(self.out), "--cli", str(self.stub),
                   "--game-root", str(self.game), "--no-render")
        r = json.loads((self.out / "results/Cool-Mod.json").read_text())
        self.assertEqual(r["kind"], "archive")
        ext = self.out / "extracted/Cool-Mod"
        self.assertTrue((ext / "Maps/DM-Zip.ut2").is_file())
        self.assertTrue((ext / "Extra/Pack.umod.x/Textures/FromUmod.utx").is_file())
        paths = {p["path"] for p in r["packages"]}
        self.assertEqual(paths, {"Maps/DM-Zip.ut2", "Extra/Pack.umod.x/Textures/FromUmod.utx"})


class HelperTests(unittest.TestCase):
    def test_overlay_mod_wins_and_clash_keeps_original(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            game = make_game(t / "game")
            mod = t / "mod"
            a = write(mod / "Textures/stock.utx")  # case-insensitive override of Stock.utx
            b = write(mod / "sub/Textures/Stock.utx")  # second mod file, same name
            m = write(mod / "Maps/DM-New.ut2")
            ov = sweep.build_overlay(t / "ov", game, [mod], sweep.UE2_FOLDERS)
            self.assertEqual(os.readlink(t / "ov/Textures/stock.utx"), str(a))
            self.assertFalse(os.path.lexists(t / "ov/Textures/Stock.utx"))
            self.assertEqual(ov["clashes"], [str(b)])
            self.assertEqual(ov["overrides"], ["Textures/Stock.utx"])
            self.assertEqual(os.readlink(t / "ov/Textures/Other.utx"), str(game / "Textures/Other.utx"))
            self.assertTrue((t / "ov/Maps/DM-Stock.ut2").exists())  # stock lowercase maps merged in
            self.assertEqual(ov["where"][str(m)], str(t / "ov/Maps/DM-New.ut2"))
            self.assertTrue((t / "ov/Animations").is_symlink())  # untouched stock folder linked whole

    def test_fix_backslashes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)
            write(t / "System\\Mod.u", "x")
            write(t / "..\\evil.u", "x")
            sweep.fix_backslashes(t)
            self.assertTrue((t / "System/Mod.u").is_file())
            self.assertTrue((t / "evil.u").is_file())

    def test_wav_problem(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            t = Path(tmp)

            def wav(name: str, frames: int, fmt_tag: int = 1) -> Path:
                data = b"\0" * frames
                fmt = struct.pack("<HHIIHH", fmt_tag, 1, 22050, 22050, 1, 8)
                body = b"WAVE" + b"fmt " + struct.pack("<I", 16) + fmt + b"data" + struct.pack("<I", len(data)) + data
                return _bytes(t / name, b"RIFF" + struct.pack("<I", len(body)) + body)

            self.assertIsNone(sweep.wav_problem(wav("ok.wav", 10)))
            self.assertIsNone(sweep.wav_problem(wav("adpcm.wav", 10, fmt_tag=2)))
            self.assertEqual(sweep.wav_problem(wav("empty.wav", 0)), "empty")
            self.assertTrue(sweep.wav_problem(_bytes(t / "x.wav", b"OggS....")).startswith("unreadable"))

    def test_signature_groups_paths_names_and_numbers(self) -> None:
        a = sweep.signature("Error: /a/b/Foo.utx: export 12 'Rock' implausible count 99")
        b = sweep.signature("Error: /c/Bar.usx: export 7 'Wall' implausible count 3")
        self.assertEqual(a, b)
        self.assertEqual(a, "<path>: export <n> <name> implausible count <n>")

    def test_assign_ids_are_unique_and_stable(self) -> None:
        pairs = sweep.assign_ids([Path("/x/Mod"), Path("/y/Mod"), Path("/z/Pack.zip")], {"/y/Mod": "Mod-old"})
        self.assertEqual([sid for _, sid in pairs], ["Mod", "Mod-old", "Pack"])


def _bytes(p: Path, data: bytes) -> Path:
    p.write_bytes(data)
    return p


if __name__ == "__main__":
    unittest.main()
